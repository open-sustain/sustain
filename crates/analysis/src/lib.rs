// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! Audio analysis for Sustain — pure DSP, no I/O beyond reading the
//! audio file the caller hands us.
//!
//! [`Analyzer`] is the single public surface: a stateful,
//! capability-driven analyzer that owns a single track and caches the
//! decoded audio shared between bands. Callers pick exactly which bands
//! they want by calling [`Analyzer::tempo`], [`Analyzer::key`],
//! [`Analyzer::acoustics`], and [`Analyzer::waveform`] independently —
//! a method that is never called does no work of its own. This is the API
//! the background scheduler uses, so toggling off (say) waveform
//! generation in Preferences actually skips the waveform decode pass. The
//! one exception is loudness: every decode meters it channel by channel,
//! because the channels are gone once mixed down to the mono the bands
//! read, so a tempo- or key-only decode pays for a meter it does not read
//! (about half a millisecond per second of 48 kHz stereo).
//!
//! ## Analysis windows
//!
//! The tempo's metrical level is read off a **centered** window — the
//! middle `BPM_KEY_WINDOW_SECS` of the track — not the opening seconds.
//! The intro of a track (especially electronic music) is the least
//! representative part: sparse, tame, often beatless. The middle is
//! where the groove actually lives. The window is seeked to, so a long
//! file's lead-in is not decoded; only a file whose format cannot seek
//! is decoded from the top, its lead-in dropped as it streams.
//!
//! The key reads the **whole** normal-length track, so it does not hang
//! on which section the middle falls in, a segment of at most
//! `KEY_SEGMENT_SECS` at a time; a long track's key is read off the
//! centered window.
//!
//! Tracks are tiered by length to keep the working set bounded:
//!
//! * **Normal** (≤ 15 min, `LONG_TRACK_THRESHOLD_SECS`): acoustics
//!   measure the whole track (so the loudness guard's short-term max
//!   sees a real finale, §7), and the waveform renders the whole track
//!   at full detail.
//! * **Long** (> 15 min — classical movements, DJ mixes, podcasts):
//!   acoustics measure a centered `ACOUSTICS_LONG_WINDOW_SECS` sample
//!   instead of the whole track, and the **waveform is skipped
//!   entirely** ([`Analyzer::waveform`] answers `None`). A
//!   whole-track decode of a two-hour file is gigabytes of working set
//!   for a feature that, at that length, is a coarse smear nobody
//!   scrubs. A Pioneer export of such a track therefore carries no
//!   waveform either (#291).
//!
//! The length comes from the library's stored duration. A track whose
//! stored duration is missing or wrong is decoded as normal-length, but
//! the decode keeps at most `LONG_TRACK_THRESHOLD_SECS` of it (#433): one
//! that runs past is read as long, except that with no length to centre
//! on it has no acoustics at all, and its tempo and key are read off the
//! centre of the part decoded.
//!
//! The windows nest — the BPM/key window is always the centre of the
//! acoustics window — so when `audio` analysis is enabled the acoustics
//! decode is computed once and BPM/key slice their window out of it for
//! free. On a normal-length track tempo and key decode the whole track,
//! which they share with the audio pass.
//!
//! ## Tempo and beat grid
//!
//! The tempogram over the centered window settles the tempo's metrical
//! level to the beat. The beat tracker (`beat_tracking`) then measures
//! the tempo to the hundredth near that estimate and places a constant
//! beat grid, both by combing onset envelopes — kick band and full band
//! — over the **whole** normal-length track: a grid is one tempo and
//! phase fitted to every beat, and a window cannot see the drift a
//! hundredth of a beat accumulates over minutes. Tempo therefore decodes
//! the whole track, which the waveform and acoustics share when they are
//! requested too. Long tracks get a tempo refined over the centered
//! window and no grid.
//!
//! The Analyzer composes the vendored `sustain_dsp` primitives directly
//! (chroma extractor for the STFT, period tempogram for BPM, key detector
//! for key). The vendored core is deliberately just those primitives: it
//! omits the upstream `analyze_audio` compute-everything orchestration,
//! which always computes every band, so calling it for "BPM only" would
//! still pay for chroma + key detection. The trade-off is that we forgo
//! that orchestration's confidence-boosting heuristics (multi-resolution
//! tempogram, onset consensus); accuracy on a 200-track validation set was
//! measured at ~85% with the plain tempogram path versus ~92% with the
//! full orchestration. The maintainer's call is that 7 percentage points
//! is the right price for an honest skip path.
//!
//! Persistence, paced scheduling, and "needs analysis" bookkeeping
//! live in `sustain-library-store` and `sustain-app-runtime`
//! respectively. This crate touches the filesystem only to read the
//! audio file.

mod audio_bytes;
mod bands;
mod beat_tracking;
mod decode;
mod downbeat;
mod loudness;
mod mp4_presentation;
#[cfg(test)]
mod test_audio;
mod waveform;

use std::cell::OnceCell;
use std::path::PathBuf;

// Re-exported from sustain_domain so callers can `use sustain_analysis::*`
// without also pulling sustain_domain into their imports for what is
// conceptually one cohesive surface. The canonical home for these types
// is the domain layer — the storage crate needs them but should not
// pull in symphonia / stratum-dsp.
pub use sustain_domain::{
    AcousticFeatures, AnalyzerVersions, BandScale, BeatGrid, Bpm, DETAIL_SEGMENTS_PER_SECOND,
    MusicalKey, PREVIEW_SEGMENT_COUNT, TrackAnalysis, WaveformSegment, WaveformSegments,
};

use std::time::Duration;

use decode::{DecodedAudio, DecodedRegion, decode_full, decode_window};
use sustain_dsp::{
    CHROMA_FMAX_HZ, Hpcp, KeyTemplates, TuningEvidence, compute_hpcp, compute_stft, detect_key,
    detect_spectral_flux_onsets, emphasize_harmonic, estimate_bpm_tempogram,
    pitch_class_log_shares,
};

pub use downbeat::{BAR_FEATURE_COUNT, BarPositionFeatures};
pub use waveform::WaveformTiers;

/// The version of the DSP behind each analysis capability. A
/// capability's version is bumped when a change to its algorithm would
/// invalidate the values stored for it. The storage layer compares each
/// capability's stored attempt against its version to decide whether a
/// track should be re-queued by the runtime scheduler — no migration
/// code, just a version bump the scheduler walks past in the
/// background, measuring again only the capability that changed.
///
/// Up to version 15 the three capabilities shared one version, and
/// every change advanced all three:
///
/// Version 2: the BPM and key bands now route through
/// `stratum_dsp::features::*` directly via [`Analyzer`] instead of
/// `stratum_dsp::analyze_audio`'s compute-everything orchestration, so
/// previously-attempted rows must be re-attempted under the new
/// capability-driven pipeline.
///
/// Version 3: the audio pass gained the perceptual acoustic feature
/// set (loudness, onset density, timbral band ratios, low-band
/// variation, tonalness) Smart Shuffle consumes. Tracks attempted under
/// version 2 have no `track_acoustics` row, so they must be re-attempted.
///
/// Version 4: BPM/key moved from the opening 120 s to a *centered*
/// window, and long tracks (> 15 min) now measure acoustics over a
/// centered 8-min sample with the waveform skipped. The values these
/// produce differ from version 3, so previously-attempted rows must be
/// re-attempted. Note the storage layer's `FILL_*_IF_NULL` policy: a
/// re-attempt overwrites acoustics but leaves an existing BPM/key value
/// in place (it never clobbers a populated field), so an existing
/// library only picks up the new centered BPM/key on a wipe-and-rescan
/// — the documented pre-release workflow.
///
/// Version 5: waveform detail windows are laid out on the exact Pioneer
/// half-frame timeline (150 entries per second), including for sample
/// rates that are not divisible by 150.
///
/// Version 6: the key detector can now select minor keys. Through version 5
/// it normalized the major and minor template-match scores by their own
/// separate maxima before comparing across modes, which (because the
/// templates are L2-normalized) tied the top major and top minor candidate
/// and the tie-break always picked major — so it never output a minor key on
/// real audio (#192). A single shared-maximum scaling restores honest
/// cross-mode comparison; key outputs change for any track that is actually
/// in a minor key, so previously-attempted rows must be re-attempted. (Per
/// the `FILL_*_IF_NULL` policy noted under version 4, an existing populated
/// key is only replaced on a wipe-and-rescan.)
///
/// Version 7: the key detector now scores with mean-centered (Pearson)
/// correlation — the actual Krumhansl-Schmuckler metric — instead of a raw
/// dot product against the L2-normalized profiles. The raw dot product
/// correlated against the baseline energy real polyphonic audio spreads
/// across every pitch class, which systematically favored the denser minor
/// profile and made the detector predict minor for ~98–100% of real tracks
/// (#192); centering both the aggregated chroma and the profile removes that
/// bias. Measured across GiantSteps Key, FMAK, and a private set, major-track
/// MIREX roughly tripled (≈6–10% → ≈25–32%) while minor-track accuracy
/// regressed only moderately, so key outputs change for many tracks and
/// previously-attempted rows must be re-attempted (subject to the same
/// `FILL_*_IF_NULL` wipe-and-rescan policy as above).
///
/// Version 8: key detection now runs on its own dedicated STFT
/// (`KEY_STFT_FRAME_SIZE`, 8192-point) instead of reusing the 2048-point
/// tempogram STFT. The tempo frame's ~21.5 Hz bins cannot separate
/// adjacent semitones below ~360 Hz, smearing the low-register harmonic
/// energy chroma depends on; the 8192-point frame's ~5.4 Hz bins keep
/// adjacent semitones' peaks two bins apart down to ~180 Hz. Scoring, profiles, and the chroma mapping
/// are unchanged — only the spectrogram feeding chroma is finer — but the
/// chroma, and so the detected key, change for many tracks, which must be
/// re-attempted under the same `FILL_*_IF_NULL` wipe-and-rescan policy.
///
/// Version 9: key detection now runs a median-filter
/// harmonic-percussive separation (`emphasize_harmonic`, `KEY_HPSS_*`) over
/// the key STFT before chroma, attenuating percussive/broadband energy that
/// otherwise spreads across every pitch class and dilutes the profile. Only
/// the spectrogram feeding chroma changes — STFT, scoring, profiles, and the
/// chroma mapping are all unchanged — but the chroma, and so the detected key,
/// shift for many tracks, which re-attempt under the same `FILL_*_IF_NULL`
/// wipe-and-rescan policy. BPM is untouched.
///
/// Version 10: key detection now builds its pitch-class profile with a core
/// Harmonic Pitch Class Profile (`compute_hpcp`) instead of the vendored
/// band-summed chroma. HPCP derives the profile from the spectrum's *peaks* —
/// spectral peak picking with quadratic (QIFFT) interpolation, energy
/// weighting, and a squared-cosine pitch-class window — so the noise floor
/// between partials no longer dilutes the profile. The HPSS front-end, the STFT
/// size, the `[100, 5000] Hz` band, the 440 Hz pitch-class grid, and the entire
/// detector (templates, mean-centered Pearson, cross-mode rescale,
/// circle-of-fifths bonus, L2 normalization) are all unchanged — only how the
/// spectrogram becomes a chroma vector. The detected key shifts for many
/// tracks, which re-attempt under the same `FILL_*_IF_NULL` wipe-and-rescan
/// policy. BPM is untouched.
///
/// Version 11: the HPCP front-end adds harmonic summation — each spectral peak
/// now also credits the pitch classes of its first eight *subharmonics*
/// (`freq / h`, decayed by `0.6` per harmonic), folding overtone energy back
/// onto the fundamentals it could belong to. This counters the systematic v10
/// leak whereby a tonic's 5th harmonic (its major third) inflated the
/// major-third bin and biased minor-key audio toward the parallel major. Only
/// the chroma mapping changes — HPSS, STFT, band, grid, peak picking, energy
/// weighting, window, and the entire detector are unchanged. The detected key
/// shifts for some tracks, which re-attempt under the same `FILL_*_IF_NULL`
/// wipe-and-rescan policy. BPM is untouched.
///
/// Version 12: the HPCP front-end estimates the recording's tuning before
/// binning — the energy-weighted circular mean of every peak's deviation from
/// the 440 Hz grid — and re-references every pitch class to it, so audio
/// mastered or recorded off concert pitch is no longer smeared across two bins.
/// The estimate is parameter-free and self-zeroing (already-on-grid material is
/// left untouched). Only the chroma mapping changes — HPSS, STFT, band, peak
/// picking, energy weighting, window, harmonic summation, and the detector are
/// unchanged. The detected key shifts for some tracks, which re-attempt under
/// the same `FILL_*_IF_NULL` wipe-and-rescan policy. BPM is untouched.
///
/// Version 13: tempo analysis also places a beat grid. The tempogram still
/// picks the metrical level; a comb over onset envelopes then measures the
/// tempo to the hundredth of a beat and phases the grid against the kick and
/// full-band onsets. Every track re-attempts its tempo so that it gains a
/// grid. A tempo the library already holds stays under `FILL_*_IF_NULL`; the
/// grid is stored beside it whatever it says, and consumers judge whether the
/// two agree. Key and waveforms are untouched.
///
/// Version 14: the grid's beat-or-off-beat choice reads the kick envelope
/// within an eighth of a beat of each candidate phase instead of at it. A
/// kick's low-band envelope can peak a few milliseconds away from the
/// full-band attack the phase comes from (a sub swelling after its click),
/// and read at the attack's exact instant it lost to an off-beat bass line.
/// Tempo, key and waveforms are untouched; every track re-attempts so its
/// grid is placed again.
///
/// Version 15: the tempogram's metrical level is checked against the
/// faster levels it confuses with a figure of three or four beats (×3/2,
/// ×4/3), and one replaces it where the kick lands clearly more squarely on
/// its beats. On development dance material this turned 9 of 23 in-range
/// metrical errors (house at two thirds of its tempo, mostly) into the
/// right tempo and broke none. The key templates are no longer
/// Krumhansl–Kessler's listening-test profiles but profiles learned from
/// this front end's own chroma on 3,485 human-labelled tracks; on each of
/// the three training corpora, held out in turn, strict key agreement
/// rose by 3 to 17 points, and on 2,499 tracks of the maintainer's library
/// agreement with rekordbox rose from 72.2 % to 81.2 % strict. AAC files
/// in an MP4 container are decoded without the encoder's priming, as the
/// container records it and as GStreamer and Pioneer players present them
/// (`mp4_presentation`); their beats and waveforms had sat 23 to 48 ms
/// late. Other files' waveforms are untouched. Silence, whose chroma holds
/// no tonal evidence, has no key; it used to come out C major, the first
/// key in tie-break order.
///
/// From here on each capability has its own version.
///
/// Key version 16: the key is the one a learned multinomial logistic
/// regression finds most probable, rather than the template correlating
/// best with the mean chroma. The log share each pitch class takes of the
/// chroma is weighed by each key's template — 24 weights, one vector per
/// mode rotated onto each tonic, learned from the same 3,485
/// human-labelled tracks (`analysis-bench learn-key-weights`). The
/// circle-of-fifths bonus is gone: it never changed which key won.
/// Scored on each public corpus with weights learned from the other two,
/// exact agreement rose from 52.8 to 61.1 % on GiantSteps Key and from
/// 55.4 to 58.0 % on GiantSteps MTG Key, and held at 52 % on FMAK. The
/// key also reads the whole of a normal-length track rather than its
/// centered two minutes, in two-minute segments (`KEY_SEGMENT_SECS`). On
/// 2,500 tracks of the maintainer's library the two together raise strict
/// agreement with rekordbox from 81.2 % to 85.7 %, and on the 115 whose
/// files carry a key tag, strict agreement with the tag from 82.6 % to
/// 84.3 %. Every key is measured again; one Sustain measured replaces the
/// stored one, a key imported or typed is kept. BPM and audio are
/// untouched.
///
/// Key version 17: three corrections to the key front end, the templates
/// learned again for it. The tuning is estimated over the whole track:
/// read in segments, each segment had its own, and two segments either
/// side of a quarter-tone could bin the same note a semitone apart; each
/// segment now joins the grid of the track's tuning
/// (`Hpcp::into_frames_tuned_to`). Harmonic summation is gone: it blurred
/// every peak onto its fifth below, and the learned templates already
/// weigh the overtones. The key frame scales with the sample rate
/// (`key_stft_frame_size`), so a 96 kHz file is no longer read with bins
/// twice as wide. Held out, exact / strict agreement rose from 61.1 / 79.8
/// to 62.3 / 81.0 % on GiantSteps Key, 57.9 / 74.7 to 58.5 / 74.7 % on
/// GiantSteps MTG Key and 52.1 / 75.6 to 53.6 / 76.8 % on FMAK; on the
/// 377 library tracks whose files carry another tool's key, strict
/// agreement with it went from 88.6 to 89.4 % (rekordbox: 85.7 %). The key
/// takes about a fifth less CPU. Every key Sustain measured is measured
/// again.
///
/// BPM version 16: the bar's first beat is the one a learned model scores
/// highest (`downbeat`), not the one the spectrum changes most into. Each
/// of the four positions is read by the change into it in every band, the
/// onset on it, its novelty against two and four beats, and whether the
/// music starts on it — a track's first bar is most often whole. The 28
/// weights are learned from 434 GTZAN and 272 Ballroom clips with human
/// downbeats and 659 library tracks against rekordbox's grids
/// (`analysis-bench learn-downbeat-weights`). Scored on each set with
/// weights learned from the other two, the downbeat on grids aligned with
/// the reference went from 49.3 to 52.5 % on GTZAN, 42.3 to 54.4 % on
/// Ballroom and 75.0 to 85.1 % against rekordbox. Tempo and beats are
/// untouched; every grid is placed again for its bars.
///
/// BPM version 17: the metrical level check works both ways and reaches a
/// figure of five beats. v15 only tried the faster levels ×3/2 and ×4/3,
/// on how squarely the kick lands on a beat. The check now tries ×3/2,
/// ×4/3, ×5/4 and their inverses, each measured within 3 % of its tempo
/// rather than at the range's edge, and a level that wins is checked
/// against its own alternatives in turn. Per-beat kick strength still
/// decides for a faster level; it cannot for a slower one — a sparse kick
/// lands on fewer beats more squarely — so a slower level also has to
/// catch no less of the kick and of the mid band in total than the one it
/// replaces (`MetricalLevel::replaces`). Against rekordbox, 6 of the 953
/// development tracks and 7 of the 590 held out come right and none goes
/// wrong; against human annotations, 27 of GiantSteps Tempo's 661 tracks,
/// 41 of GTZAN's 933 and 17 of Ballroom's 523 come right and none goes
/// wrong. Every tempo and grid is measured again.
///
/// Audio version 16 (#344): loudness is ITU-R BS.1770-4's. It used to be
/// read from the mono mix through a filter that was not the K-weighting,
/// over disjoint blocks gated only absolutely; a 1 kHz tone read 9.5 LU
/// low and a 100 Hz one 48 LU low. It is now metered during decode,
/// channel by channel through the two-stage K-weighting, weighted by
/// channel position (the LFE not at all), over 400 ms blocks overlapping
/// by 75 % and gated absolutely and relatively (`loudness`). It reads the
/// EBU Tech 3341 and 3342 reference cases as specified, and the integrated
/// loudness of mono and stereo tones at 44.1 and 48 kHz as FFmpeg's
/// `ebur128` does within 0.1 LU (FFmpeg weighs the rear
/// channels of a 7.1 layout as surround ones; BS.1770-4 weighs them as the
/// front ones, as here). Short-term windows are 3 s, 100 ms apart, the
/// last ending at the end of the stream, and ungated; the loudness
/// range's relative gate is taken against their mean, not the loudest.
/// The acoustic pass needs one second of audio, not 44,100 samples, so a
/// clip at a low sample rate is measured like any other, and one shorter
/// than a second at a high rate no longer is. Each waveform
/// band keeps its own scale, and the tiers now record how the band peaks
/// compare (`BandScale`), so the colour an export draws from them shows
/// the balance between the bands; each band filter stands on its own, so
/// a band the sample rate cannot carry reads zero without silencing the
/// others; and a decoded sample that is not a finite number is read as
/// silence rather than poisoning the filters after it. Every track's
/// acoustics and waveform are measured again.
///
/// Tempo and key are not measured again, though they read the same decode.
/// Three changes reach them: non-finite samples now read as silence,
/// channels are mixed in f64 (a quiet channel beside loud ones that cancel
/// is far less often rounded away), and the windows tempo and a long
/// track's key are read from now need one second of audio rather than
/// 44,100 samples (`MIN_ANALYSIS_SECS`). A file that decodes to non-finite
/// samples, a multichannel file whose loud channels cancel, or a window
/// between one second and 44,100 samples long can now yield a different
/// tempo or key, but such files are too rare to
/// measure every library's tempo and key again for. They keep their
/// earlier result until a tempo or key version measures them again.
///
/// Deliberately *not* gated here: the audio *decoder* library version.
/// The symphonia 0.5 → 0.6 migration changes some lossy-format (e.g. MP3)
/// decoded samples slightly — enough to shift waveform/acoustics and,
/// rarely, a BPM estimate — but the band split, BPM/key engine, and
/// waveform encoding (the things this version actually gates) are
/// unchanged, and PCM/WAV decode is bit-identical. Re-deriving every
/// existing library's audio pass for sub-perceptual decoder rounding would
/// be disproportionate, so the decoder migration does not advance this
/// version on its own: existing rows keep their values; only
/// newly-analyzed tracks use the 0.6 decode.
///
/// Likewise *not* gated: the #192 vendoring of the BPM/key/STFT/onset/loudness
/// DSP out of the published `stratum-dsp` crate into `sustain-dsp`. The
/// vendored full-band path reproduces the previous BPM/acoustics/waveform
/// byte-for-byte on the synthetic corpus, so stored values' meaning is
/// unchanged — key merely becomes deterministic on ambiguous ties (which the
/// storage layer's `FILL_*_IF_NULL` policy never re-clobbers anyway).
pub const ANALYZER_VERSIONS: AnalyzerVersions = AnalyzerVersions {
    bpm: 17,
    key: 17,
    audio: 16,
};

/// DSP tunables exposed to callers. The default mirrors Sustain's
/// shipped BPM-detection preset — 76–155 BPM, the `BpmRange` default
/// surfaced in the Analysis preferences tab — so a caller that does not
/// thread the user's setting through still octave-normalizes into the
/// same window the app uses.
///
/// Capability gating (which bands to compute) is **not** in this
/// struct — that lives on the call site, which simply chooses which
/// [`Analyzer`] methods to invoke. The window placement and long-track
/// tiering are not tunables either; they are fixed policy
/// (`BPM_KEY_WINDOW_SECS`, `LONG_TRACK_THRESHOLD_SECS`,
/// `ACOUSTICS_LONG_WINDOW_SECS`). Anything in here is DSP tuning every
/// band-method-call uses identically.
#[derive(Clone, Copy, Debug)]
pub struct AnalysisOptions {
    /// Lower bound of the BPM range used for octave normalization
    /// (detected BPM is doubled while below this value, if doubling
    /// keeps it inside the range).
    pub min_bpm: f32,
    /// Upper bound of the BPM range used for octave normalization
    /// (detected BPM is halved while above this value, if halving
    /// keeps it inside the range).
    pub max_bpm: f32,
}

impl Default for AnalysisOptions {
    fn default() -> Self {
        Self {
            min_bpm: 76.0,
            max_bpm: 155.0,
        }
    }
}

/// What [`Analyzer::tempo`] measures.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tempo {
    /// The tempo, to the hundredth of a beat. When there is a grid, its
    /// tempo.
    pub bpm: Bpm,
    /// The beats, when the whole track was measured.
    pub beat_grid: Option<BeatGrid>,
}

/// Failure modes produced by the DSP pipeline. The per-band
/// [`Analyzer`] methods return one when the audio they read cannot be
/// opened or decoded, so a caller tells an undecodable file from one that
/// decoded with nothing to detect; it is what reaches
/// `record_analysis_attempt_failure`. `Clone`, because one failed decode
/// answers every band that reads it.
#[derive(Debug, Clone, thiserror::Error)]
pub enum AnalysisError {
    #[error("failed to open audio file {path}: {source}")]
    OpenFailed {
        path: String,
        #[source]
        source: std::sync::Arc<std::io::Error>,
    },
    #[error("audio decoder error for {path}: {message}")]
    DecoderError { path: String, message: String },
    #[error("audio file {path} contains no usable audio track")]
    NoAudioTrack { path: String },
    #[error("audio file {path} is too short for analysis ({samples} samples)")]
    TooShort { path: String, samples: usize },
    #[error("DSP engine failed for {path}: {message}")]
    DspFailed { path: String, message: String },
}

/// Length (seconds) of the centered window the tempogram measures the
/// tempo's metrical level over, and the key is read from on long tracks.
/// Long enough for a reliable tempogram + chroma estimate, short enough
/// that the working set stays bounded and the window stays inside a
/// single musical section (so a track that changes tempo does not
/// smear). Matches the upstream rhythmbox-to-pioneer-xdj-exporter
/// figure, now centered rather than taken from the opening.
const BPM_KEY_WINDOW_SECS: f64 = 120.0;

/// Track length (seconds) above which a track is treated as *long*:
/// acoustics measure a centered sample rather than the whole track, and
/// the waveform is skipped. 15 minutes is comfortably past any normal
/// song and lands on the classical-movement / DJ-mix / podcast material
/// where whole-track analysis is both expensive and low-value.
const LONG_TRACK_THRESHOLD_SECS: f64 = 15.0 * 60.0;

/// Length (seconds) of the centered acoustics sample on long tracks. 8
/// minutes is a generous, representative slice of the body of a long
/// piece while keeping the decode + STFT bounded (a two-hour file would
/// otherwise be gigabytes of working set per worker).
const ACOUSTICS_LONG_WINDOW_SECS: f64 = 8.0 * 60.0;

/// The least audio, in seconds, three regions must hold to be analysed:
/// the region acoustics measure, the centered BPM/key window the tempogram
/// reads, and that window when it is the one a long track's key is read
/// from. Below that the FFT windows do not have enough material and the
/// DSP either errors or returns garbage. A duration, not a sample count,
/// so a track at a low sample rate is held to the same length as any
/// other (#344). The key of a normal-length track reads the whole track
/// and no minimum.
///
/// Up to audio version 15 this was 44,100 samples whatever the rate. Only
/// a region between one second and 44,100 samples long is affected: at a
/// rate below 44.1 kHz it is now analysed, at a rate above it no longer
/// is.
const MIN_ANALYSIS_SECS: f64 = 1.0;

/// Whether `audio` is long enough to analyse (`MIN_ANALYSIS_SECS`).
fn long_enough(audio: &DecodedAudio) -> bool {
    audio.samples.len() as f64 >= MIN_ANALYSIS_SECS * f64::from(audio.sample_rate)
}

/// STFT frame size for the tempogram. Matches stratum-dsp's own
/// default (`AnalysisConfig::frame_size`); short enough to keep onset
/// timing sharp for the novelty curve. Key detection no longer shares
/// this transform — it has its own larger frame (`key_stft_frame_size`, below)
/// for low-register pitch resolution.
const STFT_FRAME_SIZE: usize = 2048;

/// STFT hop size. Matches stratum-dsp's default — 75% overlap, which
/// the tempogram's novelty curve was tuned against.
const STFT_HOP_SIZE: usize = 512;

/// STFT frame size for key/chroma detection at
/// `KEY_STFT_REFERENCE_SAMPLE_RATE`, decoupled from the tempo STFT
/// (`STFT_FRAME_SIZE`). The two pull in opposite directions: the tempogram
/// wants a short frame so onset timing stays sharp, whereas chroma wants
/// frequency resolution fine enough to separate adjacent semitones in the
/// low register. At 44.1 kHz an 8192-point transform yields ~5.4 Hz bins:
/// the peaks of adjacent semitones stay two bins apart down to ~180 Hz and
/// a whole Hann main lobe (four bins) apart above ~360 Hz. The 2048-point
/// tempo frame (~21.5 Hz bins) blurs them below ~1.4 kHz.
const KEY_STFT_REFERENCE_FRAME_SIZE: usize = 8192;

/// The sample rate `KEY_STFT_REFERENCE_FRAME_SIZE` is meant for: that of
/// the corpora the key templates are learned from.
const KEY_STFT_REFERENCE_SAMPLE_RATE: f64 = 44_100.0;

/// The key STFT frame size at `sample_rate`: the power of two nearest to
/// the reference frame's duration, so the bins stay within a factor √2 of
/// the ~5.4 Hz the key templates are learned on — 8192 points at 32 to
/// 48 kHz, 16384 at 88.2 and 96 kHz. A fixed 8192-point frame would give
/// a 96 kHz file bins twice as wide.
fn key_stft_frame_size(sample_rate: u32) -> usize {
    let octaves = (f64::from(sample_rate) / KEY_STFT_REFERENCE_SAMPLE_RATE)
        .log2()
        .round()
        .clamp(-5.0, 5.0) as i32;
    if octaves >= 0 {
        KEY_STFT_REFERENCE_FRAME_SIZE << octaves
    } else {
        KEY_STFT_REFERENCE_FRAME_SIZE >> -octaves
    }
}

/// Longest stretch of audio (seconds) the key chroma is computed over at
/// once. The key reads the whole of a normal-length track, one segment
/// at a time, so its spectrogram never outgrows that of one segment. Two
/// minutes, the length of the centered window the key was read from
/// before, keeps the working set where it was.
const KEY_SEGMENT_SECS: f64 = 120.0;

/// HPSS harmonic-estimate median window, as a **time span** (seconds). The
/// harmonic-percussive separation that runs before chroma takes the median of
/// each frequency bin over this span to estimate the sustained (harmonic)
/// component: a tone is stationary across it, a percussive transient is not.
/// ~200 ms is roughly an eighth-to-sixteenth note — long enough to outlast
/// transients, short enough not to blur across note changes — and the order
/// Driedger & Müller use for the time-direction median. It is expressed as a
/// physical span, not a frame count, so it is invariant to sample rate;
/// [`Analyzer::key`] converts it to an odd frame count at the key STFT's hop
/// (≈5 frames at 44.1 kHz). Literature-order, not corpus-tuned.
const KEY_HPSS_HARMONIC_SPAN_SECS: f32 = 0.20;

/// HPSS percussive-estimate median window, as a **frequency span** (Hz). The
/// median of each frame over this span estimates the broadband (percussive)
/// component: wide enough to look past a narrow harmonic peak to the noise
/// floor, narrow relative to the spacing between harmonics. Expressed as a
/// physical span so it is invariant to sample rate; [`Analyzer::key`] converts
/// it to an odd bin count at the key STFT's resolution (≈37 bins at 44.1 kHz).
/// Literature-order, not corpus-tuned.
const KEY_HPSS_PERCUSSIVE_SPAN_HZ: f32 = 200.0;

/// BPM resolution (in BPM) the tempogram searches at. 1.0 BPM matches
/// the upstream default and the resolution our UI displays at.
const TEMPOGRAM_BPM_RESOLUTION: f32 = 1.0;

/// Band-split crossovers (Hz) for the acoustic brightness ratios.
/// Matches the waveform's visual band split (`bands.rs`) so "low /
/// mid / high" means the same thing wherever it appears in the app.
const ACOUSTIC_LOW_MID_HZ: f32 = 250.0;
const ACOUSTIC_MID_HIGH_HZ: f32 = 4_000.0;

/// Percentile threshold for spectral-flux onset detection. 0.8 keeps
/// only the strongest flux peaks (matches the upstream example), so
/// the count reflects real rhythmic events rather than noise.
const ONSET_FLUX_PERCENTILE: f32 = 0.8;

/// Capability-driven, stateful analyzer for one audio file. Cheap to
/// construct — the constructor does no I/O — and caches the decoded
/// regions the band methods share, so a caller that requests BPM, key
/// and audio analysis pays for one decode of the track (each band then
/// computes its own STFT — the tempogram's short frame and key's larger
/// one).
///
/// The caches are lazy and region-keyed:
///
/// * [`Self::waveform`] uses the **whole-track** decode (`full_audio`).
/// * [`Self::acoustics`] uses the whole track on normal-length tracks
///   (sharing `full_audio` with the waveform) and a centered
///   `ACOUSTICS_LONG_WINDOW_SECS` decode on long tracks.
/// * [`Self::tempo`] uses the whole track on normal-length tracks for its
///   beat tracking, sharing `full_audio` with the waveform.
/// * [`Self::key`] uses the whole track on normal-length tracks, sharing
///   `full_audio` with the waveform, and computes its spectrogram
///   (`key_stft_frame_size`) one `KEY_SEGMENT_SECS` segment at a time.
/// * [`Self::tempo`] estimates its metrical level over a centered
///   `BPM_KEY_WINDOW_SECS` window, and on long tracks [`Self::key`]
///   reads the same window. When a larger region is already in memory,
///   the window is sliced from its centre — no extra I/O. Otherwise it is
///   decoded on its own.
///
/// The `duration_hint` (the library's stored track duration) places the
/// centered windows and classifies the track as normal vs. long without
/// a preliminary probe. When it is absent the analyzer treats the track
/// as normal and windows from the start (centering needs a length).
///
/// Every band answers `Err` when the audio it reads cannot be opened or
/// decoded (the file is gone, the decoder rejects the container, or it
/// rejects every packet of the audio track). Otherwise it answers what it measured:
/// [`Self::waveform`] always has tiers, and the other bands answer
/// `Ok(None)` when the audio holds nothing to measure (too short,
/// silent, no confident estimate). The two are different outcomes: an
/// undecodable track is a failed analysis, a decoded track with no
/// detectable tempo is an analysed one.
pub struct Analyzer {
    path: PathBuf,
    options: AnalysisOptions,
    duration_hint: Option<Duration>,
    /// Whole-track decode (waveform; acoustics on normal-length tracks).
    full_audio: OnceCell<Result<DecodedRegion, AnalysisError>>,
    /// Centered acoustics window — only populated on long tracks; normal
    /// tracks route acoustics through `full_audio`. `None` when it
    /// decoded too short to analyse.
    acoustics_window: OnceCell<Result<Option<DecodedRegion>, AnalysisError>>,
    /// Centered BPM/key window (a slice of a larger region when one is
    /// in memory, otherwise its own decode). Shared by BPM and key —
    /// they analyze the same audio region; only their spectrograms differ.
    /// `None` when it decoded too short to analyse.
    bpmkey_audio: OnceCell<Result<Option<DecodedAudio>, AnalysisError>>,
    /// Spectrogram for the tempogram, computed at `STFT_FRAME_SIZE`.
    tempo_stft: OnceCell<Option<Vec<Vec<f32>>>>,
}

impl Analyzer {
    /// Build an analyzer bound to `path` with the given DSP tunings and
    /// an optional `duration_hint` (the library's stored track length,
    /// used to place the centered windows and classify the track length
    /// without a probe). Performs no I/O — the audio file is opened
    /// lazily on the first band call.
    pub fn new(
        path: impl Into<PathBuf>,
        options: AnalysisOptions,
        duration_hint: Option<Duration>,
    ) -> Self {
        Self {
            path: path.into(),
            options,
            duration_hint,
            full_audio: OnceCell::new(),
            acoustics_window: OnceCell::new(),
            bpmkey_audio: OnceCell::new(),
            tempo_stft: OnceCell::new(),
        }
    }

    /// Whether the duration hint makes this track *long* (>
    /// `LONG_TRACK_THRESHOLD_SECS`). With no duration hint the track is
    /// treated as normal until its whole-track decode runs past the
    /// threshold ([`Self::whole_track`]).
    fn is_long_track(&self) -> bool {
        self.duration_hint
            .is_some_and(|d| d.as_secs_f64() > LONG_TRACK_THRESHOLD_SECS)
    }

    /// Tempogram tempo estimate of the centered BPM/key window, to the
    /// beat, after octave normalization to `[options.min_bpm,
    /// options.max_bpm]`. `Ok(None)` if the window is too short for
    /// analysis or the DSP engine cannot produce a confident estimate.
    fn tempogram_bpm(&self) -> Result<Option<f64>, AnalysisError> {
        let (Some(stft), Some(window)) = (self.tempo_stft()?, self.bpmkey_audio()?) else {
            return Ok(None);
        };
        let Ok(estimate) = estimate_bpm_tempogram(
            stft,
            window.sample_rate,
            u32::try_from(STFT_HOP_SIZE).unwrap_or(u32::MAX),
            self.options.min_bpm,
            self.options.max_bpm,
            TEMPOGRAM_BPM_RESOLUTION,
        ) else {
            return Ok(None);
        };
        if !(estimate.bpm > 0.0 && estimate.bpm.is_finite()) {
            return Ok(None);
        }
        Ok(Some(octave_normalize(
            f64::from(estimate.bpm),
            f64::from(self.options.min_bpm),
            f64::from(self.options.max_bpm),
        )))
    }

    /// The track's tempo and, on a normal-length track, its beat grid.
    ///
    /// The tempogram of the centered BPM/key window estimates the tempo
    /// to the beat and, with the BPM range, its octave; the beat tracker
    /// checks the estimate against the levels a comb confuses it with
    /// (three beats against two, four against three), then finds the
    /// tempo to the hundredth at that level, and the beats.
    /// A grid needs the whole track — it is one constant tempo and phase
    /// fitted to every beat — so this decodes the whole track (sharing
    /// the decode with [`Self::waveform`] and [`Self::acoustics`]). On a
    /// long track — a DJ mix, a classical movement, a podcast — no
    /// constant grid fits, so only the tempo is refined, over the
    /// centered window. `Ok(None)` if the audio is too short or has no
    /// measurable beat.
    pub fn tempo(&self) -> Result<Option<Tempo>, AnalysisError> {
        let Some((onsets, bpm)) = self.tracked_tempo()? else {
            return Ok(None);
        };
        let beat_grid = if self.whole_track()?.is_some() {
            onsets.beat_grid(bpm)
        } else {
            None
        };
        Ok(Some(Tempo { bpm, beat_grid }))
    }

    /// The beat grid [`Self::tempo`] places, and the evidence its bars
    /// were placed by, position 0 being the grid's first beat — what
    /// `analysis-bench learn-downbeat-weights` learns the downbeat model
    /// from. `Ok(None)` where [`Self::tempo`] has no grid, or the grid
    /// too few beats to read bars from.
    pub fn bar_positions(&self) -> Result<Option<(BeatGrid, BarPositionFeatures)>, AnalysisError> {
        if self.whole_track()?.is_none() {
            return Ok(None);
        }
        Ok(self.tracked_tempo()?.and_then(|(onsets, bpm)| {
            let (grid, bars) = onsets.beat_grid_and_bars(bpm)?;
            Some((grid, bars?))
        }))
    }

    /// The onsets of the audio [`Self::tempo`] reads, and the tempo they
    /// settle on.
    fn tracked_tempo(&self) -> Result<Option<(beat_tracking::Onsets, Bpm)>, AnalysisError> {
        let (min_bpm, max_bpm) = (
            f64::from(self.options.min_bpm),
            f64::from(self.options.max_bpm),
        );
        let Some(region) = self.tempo_and_key_region()? else {
            return Ok(None);
        };
        let Some(onsets) = beat_tracking::Onsets::of(&region.samples, region.sample_rate) else {
            return Ok(None);
        };
        let Some(tempogram_bpm) = self.tempogram_bpm()? else {
            return Ok(None);
        };
        let estimate = onsets.beat_level(tempogram_bpm, min_bpm, max_bpm);
        Ok(onsets
            .tempo_near(estimate, min_bpm, max_bpm)
            .map(|bpm| (onsets, bpm)))
    }

    /// The audio the tempo and the key are read from: the whole track on
    /// a normal-length track, the centered BPM/key window on a long one.
    fn tempo_and_key_region(&self) -> Result<Option<&DecodedAudio>, AnalysisError> {
        match self.whole_track()? {
            Some(region) => Ok(Some(&region.audio)),
            None => self.bpmkey_audio(),
        }
    }

    /// Detected musical key. `Ok(None)` if the chroma extraction
    /// produces no usable frames, the chroma holds no tonal evidence
    /// (silence), or the key detector's best match does not correspond
    /// to one of Sustain's 24 canonical [`MusicalKey`] variants.
    pub fn key(&self) -> Result<Option<MusicalKey>, AnalysisError> {
        Ok(self.key_chroma()?.and_then(|chroma| {
            let detection = detect_key(&chroma, &KeyTemplates::new()).ok().flatten()?;
            map_stratum_key(&stratum_key_label(&detection.key))
        }))
    }

    /// What [`Self::key`] is read from: the log share each pitch class
    /// takes of the key window's chroma (see
    /// [`sustain_dsp::pitch_class_log_shares`]). `Ok(None)` if the audio
    /// yields no chroma frames, or its chroma holds no tonal evidence
    /// (silence).
    ///
    /// The key templates are learned from these
    /// (`analysis-bench learn-key-weights`), so they match this front end
    /// rather than an idealized one.
    pub fn key_log_shares(&self) -> Result<Option<[f32; 12]>, AnalysisError> {
        Ok(self
            .key_chroma()?
            .and_then(|chroma| pitch_class_log_shares(&chroma).ok().flatten()))
    }

    /// The pitch-class frames [`Self::key`] is read from: the HPCP of the
    /// harmonic part of the whole track, one 12-bin frame per hop, on a
    /// normal-length track, and of the centered BPM/key window on a long
    /// one. `Ok(None)` if the audio yields no frames.
    ///
    /// The whole track is read so the key does not depend on which section
    /// the middle two minutes fall in — a breakdown, a bridge, a long
    /// intro. It is read in segments of at most `KEY_SEGMENT_SECS`, each
    /// with its own spectrogram, so the working set stays that of one
    /// segment however long the track.
    fn key_chroma(&self) -> Result<Option<Vec<Vec<f32>>>, AnalysisError> {
        Ok(self
            .tempo_and_key_region()?
            .and_then(|region| segmented_key_chroma(&region.samples, region.sample_rate)))
    }

    /// Both waveform tiers (preview + detail) of the whole track, or
    /// `None` on a long track, which has no waveform. Any normal-length
    /// track that decodes has them, however short or silent; a track that
    /// decodes to no samples at all answers an empty-but-valid pair (no
    /// segments), recorded as analysed rather than as a failure.
    pub fn waveform(&self) -> Result<Option<WaveformTiers>, AnalysisError> {
        Ok(self
            .whole_track()?
            .map(|full| waveform::build_tiers(&full.audio.samples, full.audio.sample_rate)))
    }

    /// Perceptual acoustic features for Smart Shuffle — loudness
    /// (integrated, short-term max, range), onset density, timbral
    /// band ratios + low-band variation, and tonalness. `Ok(None)` if the
    /// audio is too short or carries no measurable loudness (effectively
    /// silent).
    ///
    /// On a **normal-length** track this measures the whole track (the
    /// loudness guard keys off the short-term *max*, and a loud finale
    /// must still count, §7) via the same decode [`Self::waveform`]
    /// uses, so enabling waveform and acoustics together decodes the
    /// track only once. On a **long** track (> `LONG_TRACK_THRESHOLD_SECS`)
    /// it measures a centered `ACOUSTICS_LONG_WINDOW_SECS` sample
    /// instead — a whole-track decode + STFT of a two-hour file is
    /// gigabytes of working set, and the middle is a faithful proxy for
    /// the body of the piece. The STFT for the spectral features is
    /// computed here over the region's samples (acoustics is its only
    /// consumer, so it is not cached).
    pub fn acoustics(&self) -> Result<Option<AcousticFeatures>, AnalysisError> {
        Ok(self.acoustics_audio()?.and_then(measure_acoustics))
    }

    /// The whole-track decode, or `None` on a long track: one the
    /// duration hint says is long, which is not decoded whole, or one
    /// whose decode ran past `LONG_TRACK_THRESHOLD_SECS` and so holds
    /// only its start. Used by the waveform and, on normal-length tracks,
    /// by acoustics, tempo and key.
    fn whole_track(&self) -> Result<Option<&DecodedRegion>, AnalysisError> {
        if self.is_long_track() {
            return Ok(None);
        }
        let region = self
            .full_audio
            .get_or_init(|| decode_full(&self.path, LONG_TRACK_THRESHOLD_SECS))
            .as_ref()
            .map_err(Clone::clone)?;
        Ok((!region.truncated).then_some(region))
    }

    /// The region acoustics measure: the whole track on normal-length
    /// tracks (shared with the waveform), or a centered
    /// `ACOUSTICS_LONG_WINDOW_SECS` sample on long tracks. A track with
    /// no length to centre on whose decode ran past the threshold has
    /// none.
    fn acoustics_audio(&self) -> Result<Option<&DecodedRegion>, AnalysisError> {
        if self.is_long_track() {
            self.acoustics_window
                .get_or_init(|| {
                    let start = self.window_start(ACOUSTICS_LONG_WINDOW_SECS);
                    decode_window(&self.path, start, ACOUSTICS_LONG_WINDOW_SECS)
                        .map(|region| long_enough(&region.audio).then_some(region))
                })
                .as_ref()
                .map(Option::as_ref)
                .map_err(Clone::clone)
        } else {
            self.whole_track()
        }
    }

    /// The centered BPM/key window. Sliced from a larger region already
    /// in memory when one exists (the audio pass primed it), otherwise
    /// decoded on its own. We only *peek* the larger caches — never
    /// initialize them — so requesting BPM/key alone never triggers a
    /// whole-track or acoustics decode.
    fn bpmkey_audio(&self) -> Result<Option<&DecodedAudio>, AnalysisError> {
        self.bpmkey_audio
            .get_or_init(|| {
                // Only a region that decoded can be sliced. A larger region
                // that failed does not answer for this window: a damaged
                // packet fails only the region it lies in, so the window
                // is decoded on its own.
                let cached_region = self
                    .acoustics_window
                    .get()
                    .and_then(|cell| cell.as_ref().ok().and_then(Option::as_ref))
                    .or_else(|| self.full_audio.get().and_then(|cell| cell.as_ref().ok()))
                    .map(|region| &region.audio);
                let candidate = match cached_region {
                    Some(region) => center_slice(region, BPM_KEY_WINDOW_SECS),
                    None => {
                        let start = self.window_start(BPM_KEY_WINDOW_SECS);
                        decode_window(&self.path, start, BPM_KEY_WINDOW_SECS)?.audio
                    }
                };
                Ok(long_enough(&candidate).then_some(candidate))
            })
            .as_ref()
            .map(Option::as_ref)
            .map_err(Clone::clone)
    }

    /// Tempogram STFT of the centered BPM/key window, at `STFT_FRAME_SIZE`.
    /// Used only by `tempo`; key has its own larger-frame spectrogram
    /// (`key_stft`) so the two no longer share an STFT size.
    fn tempo_stft(&self) -> Result<Option<&Vec<Vec<f32>>>, AnalysisError> {
        // Pull the decoded window out first: we cannot call
        // `bpmkey_audio()` inside `get_or_init` without borrowing `self`
        // twice.
        if self.tempo_stft.get().is_none() {
            let computed = self.bpmkey_audio()?.and_then(|audio| {
                compute_stft(&audio.samples, STFT_FRAME_SIZE, STFT_HOP_SIZE).ok()
            });
            // OnceCell::set returns Err only on a concurrent init, which
            // cannot happen (OnceCell is !Sync); ignore that case.
            let _ = self.tempo_stft.set(computed);
        }
        Ok(self.tempo_stft.get().and_then(Option::as_ref))
    }

    /// Start offset (seconds) that centers a `len_secs` window in the
    /// track, from the duration hint. With no hint, window from the
    /// start (`0.0`) — centering needs a length.
    fn window_start(&self, len_secs: f64) -> f64 {
        match self.duration_hint {
            Some(duration) => ((duration.as_secs_f64() - len_secs) / 2.0).max(0.0),
            None => 0.0,
        }
    }
}

/// Copy the central `len_secs` of a decoded region into a fresh buffer.
/// Both the whole-track decode and the centered acoustics window are
/// centred on the track, so their middle `len_secs` is exactly the
/// track's centered BPM/key window — no offset bookkeeping needed. A
/// region shorter than the window is returned whole.
fn center_slice(region: &DecodedAudio, len_secs: f64) -> DecodedAudio {
    let want = (len_secs * region.sample_rate as f64) as usize;
    let samples = if region.samples.len() <= want {
        region.samples.clone()
    } else {
        let start = (region.samples.len() - want) / 2;
        region.samples[start..start + want].to_vec()
    };
    DecodedAudio {
        samples,
        sample_rate: region.sample_rate,
    }
}

/// The perceptual acoustic features of `region` (see
/// [`Analyzer::acoustics`]). `None` if it is too short or carries no
/// measurable loudness (effectively silent).
fn measure_acoustics(region: &DecodedRegion) -> Option<AcousticFeatures> {
    let DecodedRegion {
        audio, loudness, ..
    } = region;
    let (samples, sample_rate) = (&audio.samples, audio.sample_rate);
    if !long_enough(audio) {
        return None;
    }
    let stft = compute_stft(samples, STFT_FRAME_SIZE, STFT_HOP_SIZE).ok()?;
    if stft.is_empty() {
        return None;
    }

    let integrated_lufs = loudness.integrated()?;
    let short_term = loudness.short_term();
    let short_term_lufs_max = short_term.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    // No measurable short-term window → effectively silent, no
    // useful loudness signal to offer the picker.
    if !short_term_lufs_max.is_finite() {
        return None;
    }
    let short_term_lufs_max = short_term_lufs_max as f32;
    let loudness_range_lu = loudness::loudness_range(&short_term);

    let duration_secs = samples.len() as f32 / sample_rate as f32;
    let onset_rate_hz = onset_density(&stft, duration_secs);

    // The timbre is read from the mono mix: one whose channels cancel out
    // holds no spectrum to read it from, however loud its channels.
    let bands = band_energies(&stft, sample_rate)?;
    let tonalness = mean_tonalness(&stft)?;

    Some(AcousticFeatures {
        integrated_lufs,
        short_term_lufs_max,
        loudness_range_lu,
        onset_rate_hz,
        low_band_ratio: bands.low_ratio,
        mid_band_ratio: bands.mid_ratio,
        high_band_ratio: bands.high_ratio,
        low_band_variation: bands.low_variation,
        tonalness,
    })
}

/// Pull `bpm` into `[min, max]` by repeated doubling/halving. Tracks
/// detected at a sub-bass periodicity (typically 60 BPM downbeat for
/// a 120 BPM tune) get doubled into the main band; double-time
/// detections (typically 200 BPM for a 100 BPM tune) get halved.
fn octave_normalize(mut bpm: f64, min: f64, max: f64) -> f64 {
    if !(min > 0.0 && max > min && bpm > 0.0) {
        return bpm;
    }
    while bpm < min && bpm * 2.0 <= max {
        bpm *= 2.0;
    }
    while bpm > max && bpm / 2.0 >= min {
        bpm /= 2.0;
    }
    bpm
}

/// The key chroma of `samples`, computed one [`key_segments`] segment
/// at a time and concatenated, every segment on the pitch-class grid of
/// the tuning of the whole (see [`Hpcp::into_frames_tuned_to`]). `None`
/// if no segment yields a frame.
fn segmented_key_chroma(samples: &[f32], sample_rate: u32) -> Option<Vec<Vec<f32>>> {
    let segments: Vec<Hpcp> = key_segments(samples, sample_rate)
        .filter_map(|segment| segment_key_hpcp(segment, sample_rate))
        .collect();
    let tuning: TuningEvidence = segments.iter().map(|segment| segment.tuning).sum();
    let chroma: Vec<Vec<f32>> = segments
        .into_iter()
        .flat_map(|segment| segment.into_frames_tuned_to(tuning))
        .collect();
    (!chroma.is_empty()).then_some(chroma)
}

/// `samples` cut into the fewest equal segments of at most
/// `KEY_SEGMENT_SECS`. Equal, so the last is no sliver too short to
/// analyse.
fn key_segments(samples: &[f32], sample_rate: u32) -> std::slice::Chunks<'_, f32> {
    let longest = ((KEY_SEGMENT_SECS * f64::from(sample_rate)) as usize).max(1);
    let segments = samples.len().div_ceil(longest).max(1);
    samples.chunks(samples.len().div_ceil(segments).max(1))
}

/// The HPCP of one segment of audio, computed on the harmonic part of its
/// own key spectrogram. `None` if the segment is too short for a
/// spectrogram frame or the DSP fails.
fn segment_key_hpcp(samples: &[f32], sample_rate: u32) -> Option<Hpcp> {
    // Frame/4 = 75% overlap — the same overlap fraction as the tempo STFT
    // and the standard chroma hop, so the hop is a fixed share of the frame
    // and carries no tuning of its own.
    let frame_size = key_stft_frame_size(sample_rate);
    let hop_size = frame_size / 4;
    let stft = compute_stft(samples, frame_size, hop_size).ok()?;
    if stft.is_empty() {
        return None;
    }

    // Suppress percussive/broadband energy before chroma. The HPSS median
    // windows are physical spans, converted to odd kernel lengths at this
    // track's sample rate and the key STFT's resolution so the span — not a
    // frame/bin count — is what stays fixed across sample rates.
    let rate = sample_rate as f32;
    let freq_res = rate / frame_size as f32;
    let time_kernel = odd_kernel(KEY_HPSS_HARMONIC_SPAN_SECS, hop_size as f32 / rate);
    let freq_kernel = odd_kernel(KEY_HPSS_PERCUSSIVE_SPAN_HZ, freq_res);

    // Chroma only reads up to `CHROMA_FMAX_HZ`, so HPSS only needs that
    // band (plus the percussive median's half-window, so the top retained
    // bin keeps its neighbors). Restricting the spectrogram to it keeps the
    // separation off the high-frequency bins chroma discards. The prefix
    // slice preserves bin→frequency indexing, so chroma's output is
    // identical to running it on the full transform.
    let cutoff_bin = ((CHROMA_FMAX_HZ / freq_res).ceil() as usize + freq_kernel / 2 + 1)
        .min(stft.first().map_or(0, Vec::len));
    let banded: Vec<Vec<f32>> = stft
        .iter()
        .map(|frame| frame[..cutoff_bin].to_vec())
        .collect();
    let harmonic = emphasize_harmonic(&banded, time_kernel, freq_kernel).ok()?;

    // Core HPCP: derive the pitch-class profile from the spectrum's peaks
    // (peak-picking + QIFFT interpolation + squared-cosine weighting)
    // rather than summing every bin, on the same band and pitch-class grid
    // the band-summed path used.
    compute_hpcp(&harmonic, sample_rate, frame_size).ok()
}

/// Convert a physical span into an **odd** median-filter kernel length (≥ 1) at
/// the given resolution — `resolution` is seconds-per-frame for a time window
/// or Hz-per-bin for a frequency window. Odd lengths give the median a single
/// center sample; an even result is rounded up to the next odd. Used to derive
/// the HPSS kernels from `KEY_HPSS_*_SPAN_*` at the track's sample rate.
fn odd_kernel(span: f32, resolution: f32) -> usize {
    let raw = (span / resolution).round().max(1.0) as usize;
    raw | 1
}

/// Onset density in events per second from the spectral-flux detector.
fn onset_density(stft: &[Vec<f32>], duration_secs: f32) -> f32 {
    if duration_secs <= 0.0 {
        return 0.0;
    }
    let onsets = detect_spectral_flux_onsets(stft, ONSET_FLUX_PERCENTILE)
        .map(|onsets| onsets.len())
        .unwrap_or(0);
    onsets as f32 / duration_secs
}

/// Per-band energy fractions plus the low band's temporal variation.
struct BandEnergies {
    low_ratio: f32,
    mid_ratio: f32,
    high_ratio: f32,
    low_variation: f32,
}

/// Sum power per band (low / mid / high) across the whole STFT and
/// return each band's fraction of the total, plus the coefficient of
/// variation of the low band over time (the "kick-drum check": low =
/// steady dominant pulse, high = fluid/ambient or syncopated low end).
/// `None` when the spectrum holds no energy at all.
fn band_energies(stft: &[Vec<f32>], sample_rate: u32) -> Option<BandEnergies> {
    let bin_hz = sample_rate as f32 / STFT_FRAME_SIZE as f32;
    let (mut low_total, mut mid_total, mut high_total) = (0.0_f64, 0.0_f64, 0.0_f64);
    let mut low_fractions: Vec<f32> = Vec::with_capacity(stft.len());
    for frame in stft {
        let (mut low, mut mid, mut high) = (0.0_f64, 0.0_f64, 0.0_f64);
        for (bin, magnitude) in frame.iter().enumerate() {
            let freq = bin as f32 * bin_hz;
            let power = f64::from(*magnitude) * f64::from(*magnitude);
            if freq < ACOUSTIC_LOW_MID_HZ {
                low += power;
            } else if freq < ACOUSTIC_MID_HIGH_HZ {
                mid += power;
            } else {
                high += power;
            }
        }
        let frame_total = low + mid + high;
        if frame_total > 0.0 {
            low_fractions.push((low / frame_total) as f32);
        }
        low_total += low;
        mid_total += mid;
        high_total += high;
    }
    let grand = low_total + mid_total + high_total;
    (grand > 0.0).then(|| BandEnergies {
        low_ratio: (low_total / grand) as f32,
        mid_ratio: (mid_total / grand) as f32,
        high_ratio: (high_total / grand) as f32,
        low_variation: coefficient_of_variation(&low_fractions),
    })
}

/// Coefficient of variation (stddev / mean), clamped to a sane ceiling
/// so a near-zero mean can't blow the value up.
fn coefficient_of_variation(values: &[f32]) -> f32 {
    if values.len() < 2 {
        return 0.0;
    }
    let mean = values.iter().sum::<f32>() / values.len() as f32;
    if mean <= 0.0 {
        return 0.0;
    }
    let variance =
        values.iter().map(|v| (v - mean) * (v - mean)).sum::<f32>() / values.len() as f32;
    (variance.sqrt() / mean).min(4.0)
}

/// Mean tonalness across frames: `1 − spectral_flatness`. Spectral
/// flatness (geometric ÷ arithmetic mean of the power spectrum) is ≈1
/// for noise and ≈0 for a pure tone, so its complement rises with how
/// *pitched* the material is. Silent frames are skipped; `None` when
/// every frame is.
///
/// We use spectral flatness rather than the brief's suggested
/// chroma-energy ratio because it is self-contained (no dependency on
/// the key-detection chroma pass running) and is the textbook
/// pitched-vs-noisy measure; the brief explicitly left this open ("or
/// the key detector's own confidence").
fn mean_tonalness(stft: &[Vec<f32>]) -> Option<f32> {
    let mut sum = 0.0_f64;
    let mut count = 0_u64;
    for frame in stft {
        if let Some(tonalness) = frame_tonalness(frame) {
            sum += f64::from(tonalness);
            count += 1;
        }
    }
    (count > 0).then(|| (sum / count as f64) as f32)
}

/// Tonalness of a single frame, or `None` if the frame is silent. The
/// DC bin is skipped (it carries no pitch information).
fn frame_tonalness(frame: &[f32]) -> Option<f32> {
    let powers: Vec<f64> = frame
        .iter()
        .skip(1)
        .map(|magnitude| f64::from(*magnitude) * f64::from(*magnitude))
        .collect();
    if powers.is_empty() {
        return None;
    }
    let arithmetic_mean = powers.iter().sum::<f64>() / powers.len() as f64;
    if arithmetic_mean <= 1e-12 {
        return None;
    }
    let log_mean = powers.iter().map(|p| (p + 1e-12).ln()).sum::<f64>() / powers.len() as f64;
    let geometric_mean = log_mean.exp();
    let flatness = (geometric_mean / arithmetic_mean).clamp(0.0, 1.0);
    Some((1.0 - flatness) as f32)
}

/// Render a `sustain_dsp::Key` as the lower-case label our mapper
/// expects. `sustain_dsp::Key` exposes a `name()` accessor, but its
/// `Debug` is what other call sites use; we format explicitly so the
/// mapping table below stays canonical.
fn stratum_key_label(key: &sustain_dsp::Key) -> String {
    use sustain_dsp::Key;
    let (root, mode) = match key {
        Key::Major(idx) => (*idx, "major"),
        Key::Minor(idx) => (*idx, "minor"),
    };
    let name = match root % 12 {
        0 => "c",
        1 => "c#",
        2 => "d",
        3 => "d#",
        4 => "e",
        5 => "f",
        6 => "f#",
        7 => "g",
        8 => "g#",
        9 => "a",
        10 => "a#",
        _ => "b",
    };
    format!("{name} {mode}")
}

/// Best-effort mapping from a normalised `stratum-dsp` key label to a
/// [`MusicalKey`]. Returns `None` for labels that do not correspond
/// to one of our 24 variants (vanishingly rare — only happens for
/// non-standard names the engine might produce). Enharmonic equivalents
/// collapse onto Sustain's canonical spelling.
fn map_stratum_key(name: &str) -> Option<MusicalKey> {
    let lower = name.trim().to_ascii_lowercase();
    match lower.as_str() {
        "c major" | "cmaj" | "c" => Some(MusicalKey::CMajor),
        "c# major" | "db major" | "c#maj" | "dbmaj" | "c#" | "db" => Some(MusicalKey::DbMajor),
        "d major" | "dmaj" | "d" => Some(MusicalKey::DMajor),
        "d# major" | "eb major" | "d#maj" | "ebmaj" | "d#" | "eb" => Some(MusicalKey::EbMajor),
        "e major" | "emaj" | "e" => Some(MusicalKey::EMajor),
        "f major" | "fmaj" | "f" => Some(MusicalKey::FMajor),
        "f# major" | "gb major" | "f#maj" | "gbmaj" | "f#" | "gb" => Some(MusicalKey::GbMajor),
        "g major" | "gmaj" | "g" => Some(MusicalKey::GMajor),
        "g# major" | "ab major" | "g#maj" | "abmaj" | "g#" | "ab" => Some(MusicalKey::AbMajor),
        "a major" | "amaj" | "a" => Some(MusicalKey::AMajor),
        "a# major" | "bb major" | "a#maj" | "bbmaj" | "a#" | "bb" => Some(MusicalKey::BbMajor),
        "b major" | "bmaj" | "b" => Some(MusicalKey::BMajor),
        "c minor" | "cm" | "cmin" => Some(MusicalKey::CMinor),
        "c# minor" | "db minor" | "c#m" | "c#min" | "dbm" | "dbmin" => Some(MusicalKey::CsMinor),
        "d minor" | "dm" | "dmin" => Some(MusicalKey::DMinor),
        "d# minor" | "eb minor" | "d#m" | "d#min" | "ebm" | "ebmin" => Some(MusicalKey::EbMinor),
        "e minor" | "em" | "emin" => Some(MusicalKey::EMinor),
        "f minor" | "fm" | "fmin" => Some(MusicalKey::FMinor),
        "f# minor" | "gb minor" | "f#m" | "f#min" | "gbm" | "gbmin" => Some(MusicalKey::FsMinor),
        "g minor" | "gm" | "gmin" => Some(MusicalKey::GMinor),
        "g# minor" | "ab minor" | "g#m" | "g#min" | "abm" | "abmin" => Some(MusicalKey::AbMinor),
        "a minor" | "am" | "amin" => Some(MusicalKey::AMinor),
        "a# minor" | "bb minor" | "a#m" | "a#min" | "bbm" | "bbmin" => Some(MusicalKey::BbMinor),
        "b minor" | "bm" | "bmin" => Some(MusicalKey::BMinor),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AnalysisError, AnalysisOptions, Analyzer, BPM_KEY_WINDOW_SECS, key_segments,
        key_stft_frame_size, map_stratum_key, octave_normalize, segmented_key_chroma,
        stratum_key_label,
    };
    use std::path::PathBuf;
    use std::time::Duration;
    use sustain_domain::MusicalKey;

    #[test]
    fn octave_normalize_doubles_subbass_tempo() {
        // 60 BPM with [70..170] window doubles to 120.
        assert!((octave_normalize(60.0, 70.0, 170.0) - 120.0).abs() < f64::EPSILON);
    }

    #[test]
    fn octave_normalize_halves_double_time() {
        // 200 BPM with [70..170] window halves to 100.
        assert!((octave_normalize(200.0, 70.0, 170.0) - 100.0).abs() < f64::EPSILON);
    }

    #[test]
    fn octave_normalize_passes_in_range_unchanged() {
        assert!((octave_normalize(128.0, 70.0, 170.0) - 128.0).abs() < f64::EPSILON);
    }

    #[test]
    fn octave_normalize_keeps_value_when_no_octave_lands_in_range() {
        // A track tagged 40 BPM in a narrow [60..70] window cannot be
        // doubled (80 > 70) — return what we have rather than spin
        // forever.
        assert!((octave_normalize(40.0, 60.0, 70.0) - 40.0).abs() < f64::EPSILON);
    }

    #[test]
    fn stratum_key_labels_map_to_canonical_variants() {
        assert_eq!(map_stratum_key("C major"), Some(MusicalKey::CMajor));
        assert_eq!(map_stratum_key("c minor"), Some(MusicalKey::CMinor));
        assert_eq!(map_stratum_key("D# major"), Some(MusicalKey::EbMajor));
        assert_eq!(map_stratum_key("F# minor"), Some(MusicalKey::FsMinor));
        assert_eq!(map_stratum_key("Bb"), Some(MusicalKey::BbMajor));
    }

    #[test]
    fn stratum_key_labels_reject_unknown_input() {
        assert_eq!(map_stratum_key(""), None);
        assert_eq!(map_stratum_key("H major"), None);
    }

    #[test]
    fn stratum_key_label_formats_match_mapper() {
        // Every label `stratum_key_label` produces must round-trip
        // through `map_stratum_key` to a `MusicalKey`. Guard against
        // a typo introducing a label the mapper does not know.
        for root in 0_u32..12 {
            for mode in [sustain_dsp::Key::Major(root), sustain_dsp::Key::Minor(root)] {
                let label = stratum_key_label(&mode);
                assert!(
                    map_stratum_key(&label).is_some(),
                    "label {label:?} from stratum_key_label has no mapper entry"
                );
            }
        }
    }

    #[test]
    fn every_band_of_a_missing_file_reports_it_unopenable() {
        let analyzer = Analyzer::new(
            PathBuf::from("/does/not/exist/sustain_tests_missing.flac"),
            AnalysisOptions::default(),
            None,
        );
        assert!(matches!(
            analyzer.tempo(),
            Err(AnalysisError::OpenFailed { .. })
        ));
        assert!(matches!(
            analyzer.key(),
            Err(AnalysisError::OpenFailed { .. })
        ));
        assert!(matches!(
            analyzer.waveform(),
            Err(AnalysisError::OpenFailed { .. })
        ));
        assert!(matches!(
            analyzer.acoustics(),
            Err(AnalysisError::OpenFailed { .. })
        ));
    }

    #[test]
    fn audio_the_decoder_rejects_is_a_failure_not_an_empty_result() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("not-audio.flac");
        std::fs::write(&path, b"fLaC but nothing a decoder can read").expect("write");
        let analyzer = Analyzer::new(&path, AnalysisOptions::default(), None);
        assert!(matches!(
            analyzer.waveform(),
            Err(AnalysisError::DecoderError { .. })
        ));
        assert!(matches!(
            analyzer.acoustics(),
            Err(AnalysisError::DecoderError { .. })
        ));
        assert!(matches!(
            analyzer.tempo(),
            Err(AnalysisError::DecoderError { .. })
        ));
        assert!(matches!(
            analyzer.key(),
            Err(AnalysisError::DecoderError { .. })
        ));
    }

    #[test]
    fn a_long_track_the_decoder_rejects_fails_its_windowed_bands_too() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("not-audio.flac");
        std::fs::write(&path, b"fLaC but nothing a decoder can read").expect("write");
        let analyzer = Analyzer::new(
            &path,
            AnalysisOptions::default(),
            Some(Duration::from_secs(20 * 60)),
        );
        assert!(analyzer.is_long_track());
        assert!(matches!(
            analyzer.acoustics(),
            Err(AnalysisError::DecoderError { .. })
        ));
        assert!(matches!(
            analyzer.tempo(),
            Err(AnalysisError::DecoderError { .. })
        ));
        assert!(matches!(
            analyzer.key(),
            Err(AnalysisError::DecoderError { .. })
        ));
    }

    #[test]
    fn analyzer_constructed_lazily_without_io() {
        // Constructing an Analyzer must not touch the filesystem.
        // The path here is intentionally invalid — if the
        // constructor opened the file, this test would not even
        // compile a working analyzer for the assertion below.
        let _analyzer = Analyzer::new(
            PathBuf::from("/this/path/does/not/exist.flac"),
            AnalysisOptions::default(),
            None,
        );
        // Reaching this line proves no I/O happened in `new`; the
        // call sites lower in the method chain (bpm/key/waveform)
        // are where the actual `File::open` lives.
    }

    /// A file that records no length but runs past the long-track
    /// threshold is not analysed as a whole: it has no waveform, no
    /// acoustics and no beat grid, since the decode holds only its start.
    #[test]
    fn a_track_of_unknown_length_past_the_threshold_is_not_measured_whole() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("unknown-length.wav");
        // A click every half second at a low rate keeps the file small.
        let rate = 1_000;
        let mut samples = vec![0.0_f32; (16 * 60 * rate) as usize];
        for click in samples.iter_mut().step_by((rate / 2) as usize) {
            *click = 0.8;
        }
        crate::test_audio::write_float_wav(&path, rate, 1, &samples);
        let analyzer = Analyzer::new(&path, AnalysisOptions::default(), None);

        assert!(analyzer.waveform().expect("decode").is_none());
        assert!(analyzer.acoustics().expect("decode").is_none());
        let tempo = analyzer.tempo().expect("decode");
        assert!(tempo.is_some_and(|tempo| tempo.beat_grid.is_none()));
    }

    #[test]
    fn long_track_classification_keys_off_the_duration_hint() {
        let opts = AnalysisOptions::default();
        let path = PathBuf::from("/does/not/matter.flac");
        // 20 min > 15 min threshold → long.
        assert!(Analyzer::new(&path, opts, Some(Duration::from_secs(20 * 60))).is_long_track());
        // 4 min → normal.
        assert!(!Analyzer::new(&path, opts, Some(Duration::from_secs(4 * 60))).is_long_track());
        // Exactly the threshold is *not* long (strictly greater).
        assert!(!Analyzer::new(&path, opts, Some(Duration::from_secs(15 * 60))).is_long_track());
        // No hint → treated as normal.
        assert!(!Analyzer::new(&path, opts, None).is_long_track());
    }

    #[test]
    fn window_start_centers_the_window_in_the_track() {
        let opts = AnalysisOptions::default();
        let path = PathBuf::from("/does/not/matter.flac");
        // A 4-min (240 s) track, 120 s BPM/key window → starts at 60 s
        // (the "skip the intro" behaviour the centering subsumes).
        let normal = Analyzer::new(&path, opts, Some(Duration::from_secs(240)));
        assert!((normal.window_start(BPM_KEY_WINDOW_SECS) - 60.0).abs() < 1e-6);
        // A window longer than the track clamps to 0 (decode the whole
        // short track).
        let short = Analyzer::new(&path, opts, Some(Duration::from_secs(30)));
        assert_eq!(short.window_start(BPM_KEY_WINDOW_SECS), 0.0);
        // No hint → window from the start.
        let unknown = Analyzer::new(&path, opts, None);
        assert_eq!(unknown.window_start(BPM_KEY_WINDOW_SECS), 0.0);
    }

    #[test]
    fn key_segments_cover_the_track_in_equal_bounded_parts() {
        let rate = 100;
        let lengths = |secs: usize| -> Vec<usize> {
            key_segments(&vec![0.0; secs * rate], rate as u32)
                .map(<[f32]>::len)
                .collect()
        };
        assert_eq!(lengths(90), vec![9_000]);
        assert_eq!(lengths(120), vec![12_000]);
        assert_eq!(lengths(121), vec![6_050, 6_050]);
        assert_eq!(lengths(300), vec![10_000, 10_000, 10_000]);
        assert!(lengths(0).is_empty());
    }

    #[test]
    fn key_chroma_reads_every_segment() {
        // An A for 100 s, then a C for 150 s: two segments of 125 s. The
        // chroma holds both notes, the C a longer time, so neither segment
        // is skipped.
        let rate = 11_025_u32;
        let tone = |freq: f32, secs: f32| {
            (0..(secs * rate as f32) as usize)
                .map(move |i| 0.5 * (std::f32::consts::TAU * freq * i as f32 / rate as f32).sin())
        };
        let samples: Vec<f32> = tone(440.0, 100.0).chain(tone(523.25, 150.0)).collect();
        let chroma = segmented_key_chroma(&samples, rate).expect("chroma");
        let total =
            |pitch_class: usize| -> f32 { chroma.iter().map(|frame| frame[pitch_class]).sum() };
        let (a, c) = (total(9), total(0));
        assert!(a > 0.0 && c > a, "A {a}, C {c}");
        let frames_per_second = rate as f32 / (key_stft_frame_size(rate) / 4) as f32;
        assert!(chroma.len() as f32 > 240.0 * frames_per_second);
    }

    #[test]
    fn a_clip_at_a_low_sample_rate_is_measured_as_any_other() {
        // Four seconds at 8 kHz: 32,000 samples, fewer than one second
        // holds at 44.1 kHz. A low tone, then a mid one.
        let dir = tempfile::TempDir::new().expect("tempdir");
        let path = dir.path().join("low-rate.wav");
        let mut samples = crate::test_audio::sine(8_000, 2.0, 100.0, 0.3);
        samples.extend(crate::test_audio::sine(8_000, 2.0, 1_000.0, 0.3));
        crate::test_audio::write_float_wav(&path, 8_000, 1, &samples);
        let analyzer = Analyzer::new(&path, AnalysisOptions::default(), None);

        let acoustics = analyzer.acoustics().expect("decode the clip");
        let waveform = analyzer
            .waveform()
            .expect("decode the clip")
            .expect("a short clip has a waveform");

        assert!(acoustics.is_some(), "the clip has acoustic features");
        let segments = &waveform.detail.segments;
        let (low, mid) = (
            segments[segments.len() / 4],
            segments[segments.len() * 3 / 4],
        );
        assert!(
            low.low_band > low.mid_band,
            "the low tone lights the low band: {low:?}"
        );
        assert!(
            mid.mid_band > mid.low_band,
            "the mid tone lights the mid band: {mid:?}"
        );
    }

    #[test]
    fn a_mix_whose_channels_cancel_out_has_no_timbre_to_report() {
        // Loud in each channel, silent in the mono mix the spectrum is
        // read from: its band ratios and tonalness are not measured.
        let dir = tempfile::TempDir::new().expect("tempdir");
        let path = dir.path().join("opposite.wav");
        let tone = crate::test_audio::sine(44_100, 4.0, 1_000.0, 0.3);
        let interleaved: Vec<f32> = tone.iter().flat_map(|sample| [*sample, -*sample]).collect();
        crate::test_audio::write_float_wav(&path, 44_100, 2, &interleaved);
        let analyzer = Analyzer::new(&path, AnalysisOptions::default(), None);

        assert_eq!(analyzer.acoustics().expect("decode the file"), None);
    }

    #[test]
    fn the_key_frame_keeps_its_duration_across_sample_rates() {
        assert_eq!(key_stft_frame_size(44_100), 8_192);
        assert_eq!(key_stft_frame_size(48_000), 8_192);
        assert_eq!(key_stft_frame_size(32_000), 8_192);
        assert_eq!(key_stft_frame_size(88_200), 16_384);
        assert_eq!(key_stft_frame_size(96_000), 16_384);
        assert_eq!(key_stft_frame_size(192_000), 32_768);
        assert_eq!(key_stft_frame_size(22_050), 4_096);
        assert_eq!(key_stft_frame_size(11_025), 2_048);
    }

    #[test]
    fn center_slice_takes_the_middle_span() {
        // 10 s of mono at 1 kHz = 10_000 samples; the central 2 s is
        // samples [4000, 6000).
        let region = super::DecodedAudio {
            samples: (0..10_000).map(|i| i as f32).collect(),
            sample_rate: 1_000,
        };
        let slice = super::center_slice(&region, 2.0);
        assert_eq!(slice.sample_rate, 1_000);
        assert_eq!(slice.samples.len(), 2_000);
        assert_eq!(slice.samples.first().copied(), Some(4_000.0));
        assert_eq!(slice.samples.last().copied(), Some(5_999.0));

        // A region shorter than the window is returned whole.
        let whole = super::center_slice(&region, 30.0);
        assert_eq!(whole.samples.len(), region.samples.len());
    }
}

#[cfg(test)]
mod acoustic_tests {
    use super::{
        STFT_FRAME_SIZE, band_energies, coefficient_of_variation, frame_tonalness, mean_tonalness,
    };

    const SAMPLE_RATE: u32 = 44_100;

    /// A magnitude-spectrum frame (`frame_size/2 + 1` bins) with all
    /// energy in a single bin. Bin `b` maps to `b * SR / FRAME_SIZE` Hz.
    fn frame_with_energy_at_bin(bin: usize, magnitude: f32) -> Vec<f32> {
        let mut frame = vec![0.0_f32; STFT_FRAME_SIZE / 2 + 1];
        frame[bin] = magnitude;
        frame
    }

    #[test]
    fn band_ratios_follow_the_dominant_frequency() {
        // Bin 5 ≈ 108 Hz (low band); bin 500 ≈ 10.8 kHz (high band).
        let low_heavy = vec![frame_with_energy_at_bin(5, 1.0); 4];
        let bands = band_energies(&low_heavy, SAMPLE_RATE).expect("energy");
        assert!(
            bands.low_ratio > 0.99,
            "low tone should land in the low band, got low={} mid={} high={}",
            bands.low_ratio,
            bands.mid_ratio,
            bands.high_ratio
        );

        let high_heavy = vec![frame_with_energy_at_bin(500, 1.0); 4];
        let bands = band_energies(&high_heavy, SAMPLE_RATE).expect("energy");
        assert!(bands.high_ratio > 0.99, "high tone → high band");
    }

    #[test]
    fn steady_low_band_has_low_variation_jittery_has_high() {
        // Identical low-band frames → zero variation.
        let steady = vec![frame_with_energy_at_bin(5, 1.0); 8];
        assert!(
            band_energies(&steady, SAMPLE_RATE)
                .expect("energy")
                .low_variation
                < 1e-3
        );

        // Alternating low-only / high-only frames → the low-band
        // fraction swings between ~1 and ~0, a high coefficient of
        // variation.
        let mut jittery = Vec::new();
        for i in 0..8 {
            jittery.push(frame_with_energy_at_bin(
                if i % 2 == 0 { 5 } else { 500 },
                1.0,
            ));
        }
        assert!(
            band_energies(&jittery, SAMPLE_RATE)
                .expect("energy")
                .low_variation
                > 0.5
        );
    }

    #[test]
    fn tonalness_is_high_for_a_peak_and_low_for_a_flat_spectrum() {
        // One dominant bin → very peaky → tonalness near 1.
        let peaky = frame_with_energy_at_bin(40, 10.0);
        let peaky_tonalness = frame_tonalness(&peaky).expect("non-silent");
        assert!(peaky_tonalness > 0.9, "peak tonalness {peaky_tonalness}");

        // Flat spectrum (every bin equal) → flatness ≈ 1 → tonalness ≈ 0.
        let flat = vec![1.0_f32; STFT_FRAME_SIZE / 2 + 1];
        let flat_tonalness = frame_tonalness(&flat).expect("non-silent");
        assert!(flat_tonalness < 0.05, "flat tonalness {flat_tonalness}");

        // A silent frame contributes nothing.
        assert_eq!(frame_tonalness(&[0.0_f32; 8]), None);

        // Mean across frames sits between the two.
        let mixed = vec![peaky.clone(), flat.clone()];
        let mean = mean_tonalness(&mixed).expect("a frame");
        assert!(mean > flat_tonalness && mean < peaky_tonalness);
    }

    #[test]
    fn coefficient_of_variation_basics() {
        assert_eq!(coefficient_of_variation(&[]), 0.0);
        assert_eq!(coefficient_of_variation(&[0.5]), 0.0);
        assert_eq!(coefficient_of_variation(&[0.3, 0.3, 0.3]), 0.0);
        assert!(coefficient_of_variation(&[0.1, 0.9]) > 0.0);
    }
}
