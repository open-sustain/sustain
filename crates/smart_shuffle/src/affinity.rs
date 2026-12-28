// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! The affinity score: a transparent, masked, weighted sum of the
//! per-feature similarities, with an explicit coverage correction for
//! thin evidence (§5 of the design brief).
//!
//! ```text
//!             Σ  wᵢ · simᵢ(X, Y)     over features present in BOTH X and Y
//! affinity =  ─────────────────────
//!             Σ  wᵢ                  over features present in BOTH X and Y
//! ```
//!
//! Missing features are *masked* — dropped from both sums — never
//! imputed. But a score over two shared features is weaker evidence
//! than one over ten, so we blend toward a neutral prior by how much
//! of the total possible weight actually voted:
//!
//! ```text
//! coverage       = Σ wᵢ (shared) / Σ wᵢ (all features)
//! final_affinity = affinity · coverage + NEUTRAL_PRIOR · (1 − coverage)
//! ```
//!
//! Weights are fixed. The picker separately accounts for the opening
//! track and recent repeats, leaving the pair score independent of history.

use std::collections::HashMap;

use sustain_domain::Track;

use crate::index::SmartShuffleIndex;
use crate::similarity;

/// Neutral value a thin-evidence score is blended toward. Slightly
/// above 0.5 because, in an all-liked library, the prior on "this is a
/// fine continuation" is mildly positive (§5).
pub const NEUTRAL_PRIOR: f32 = 0.55;

// --- Affinity weights (§10) -------------------------------------------------
//
// Duration has a broad plateau. Its weight matters for changes of
// format (a short song into an hour-long mix), not ordinary song lengths.

const W_LOUDNESS: f32 = 1.40;
const W_GENRE: f32 = 1.10;
const W_TEMPO: f32 = 1.10;
const W_ONSET: f32 = 1.00;
const W_BRIGHTNESS: f32 = 0.80;
const W_GROUPING: f32 = 0.70;
const W_KEY: f32 = 0.60;
const W_TONALNESS: f32 = 0.60;
const W_YEAR: f32 = 0.60;
const W_LOW_BAND: f32 = 0.50;
const W_DATE_ADDED: f32 = 0.50;
const W_DYNAMIC_RANGE: f32 = 0.40;
const W_COMPOSER: f32 = 0.30;
const W_DURATION: f32 = 1.20;
const W_SAME_ARTIST: f32 = 0.20;
const W_SAME_ALBUM_ARTIST: f32 = 0.15;

/// The affinity features in scoring order, each a stable label for the
/// debug log plus its weight. The order is the one printed in the
/// `SUSTAIN_LOG_SMART_SHUFFLE=1` trace.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AffinityFeature {
    Loudness,
    Genre,
    Tempo,
    OnsetDensity,
    Brightness,
    Grouping,
    Key,
    Tonalness,
    Year,
    LowBandVariation,
    DateAdded,
    DynamicRange,
    Composer,
    Duration,
    SameArtist,
    SameAlbumArtist,
}

impl AffinityFeature {
    /// Every feature in scoring and trace order.
    pub const ALL: [Self; 16] = [
        Self::Loudness,
        Self::Genre,
        Self::Tempo,
        Self::OnsetDensity,
        Self::Brightness,
        Self::Grouping,
        Self::Key,
        Self::Tonalness,
        Self::Year,
        Self::LowBandVariation,
        Self::DateAdded,
        Self::DynamicRange,
        Self::Composer,
        Self::Duration,
        Self::SameArtist,
        Self::SameAlbumArtist,
    ];

    pub const fn weight(self) -> f32 {
        match self {
            Self::Loudness => W_LOUDNESS,
            Self::Genre => W_GENRE,
            Self::Tempo => W_TEMPO,
            Self::OnsetDensity => W_ONSET,
            Self::Brightness => W_BRIGHTNESS,
            Self::Grouping => W_GROUPING,
            Self::Key => W_KEY,
            Self::Tonalness => W_TONALNESS,
            Self::Year => W_YEAR,
            Self::LowBandVariation => W_LOW_BAND,
            Self::DateAdded => W_DATE_ADDED,
            Self::DynamicRange => W_DYNAMIC_RANGE,
            Self::Composer => W_COMPOSER,
            Self::Duration => W_DURATION,
            Self::SameArtist => W_SAME_ARTIST,
            Self::SameAlbumArtist => W_SAME_ALBUM_ARTIST,
        }
    }

    /// Short label for the debug log.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Loudness => "loudness",
            Self::Genre => "genre",
            Self::Tempo => "tempo",
            Self::OnsetDensity => "onset_density",
            Self::Brightness => "brightness",
            Self::Grouping => "grouping",
            Self::Key => "key",
            Self::Tonalness => "tonalness",
            Self::Year => "year",
            Self::LowBandVariation => "low_band_variation",
            Self::DateAdded => "date_added",
            Self::DynamicRange => "dynamic_range",
            Self::Composer => "composer",
            Self::Duration => "duration",
            Self::SameArtist => "same_artist",
            Self::SameAlbumArtist => "same_album_artist",
        }
    }
}

/// Compare a pool to one fixed track. Only distinct genre strings need
/// tokenisation and IDF lookup. The cache borrows live tags for one pick,
/// so edits take effect immediately without invalidation.
pub(crate) struct Reference<'a> {
    seed: &'a Track,
    index: Option<&'a SmartShuffleIndex>,
    genres: HashMap<&'a str, Option<f32>>,
}

impl<'a> Reference<'a> {
    pub(crate) fn new(index: Option<&'a SmartShuffleIndex>, seed: &'a Track) -> Self {
        Self {
            seed,
            index,
            genres: HashMap::new(),
        }
    }

    pub(crate) fn similarity(&mut self, feature: AffinityFeature, cand: &'a Track) -> Option<f32> {
        let seed = self.seed;
        let index = self.index;
        match feature {
            AffinityFeature::Loudness => similarity::loudness_similarity(seed, cand, index),
            AffinityFeature::Genre => *self
                .genres
                .entry(cand.metadata.genre.as_deref()?)
                .or_insert_with(|| similarity::genre_similarity(seed, cand, index)),
            AffinityFeature::Tempo => similarity::tempo_similarity(seed, cand),
            AffinityFeature::OnsetDensity => similarity::onset_similarity(seed, cand, index),
            AffinityFeature::Brightness => similarity::brightness_similarity(seed, cand, index),
            AffinityFeature::Grouping => similarity::grouping_similarity(seed, cand),
            AffinityFeature::Key => similarity::key_similarity(seed, cand),
            AffinityFeature::Tonalness => similarity::tonalness_similarity(seed, cand, index),
            AffinityFeature::Year => similarity::year_similarity(seed, cand),
            AffinityFeature::LowBandVariation => {
                similarity::low_band_variation_similarity(seed, cand, index)
            }
            AffinityFeature::DateAdded => similarity::date_added_similarity(seed, cand),
            AffinityFeature::DynamicRange => {
                similarity::dynamic_range_similarity(seed, cand, index)
            }
            AffinityFeature::Composer => similarity::composer_similarity(seed, cand),
            AffinityFeature::Duration => similarity::duration_similarity(seed, cand),
            AffinityFeature::SameArtist => similarity::same_artist(seed, cand),
            AffinityFeature::SameAlbumArtist => similarity::same_album_artist(seed, cand),
        }
    }
}

/// Total weight if every feature were present — the coverage
/// denominator. Computed from [`AffinityFeature::ALL`] so it can never
/// drift out of sync with the feature set.
pub fn total_affinity_weight() -> f32 {
    AffinityFeature::ALL.iter().map(|f| f.weight()).sum()
}

/// One feature's contribution to a pair's affinity, retained for the
/// debug log. `similarity` is `None` when the feature was masked.
#[derive(Clone, Copy, Debug)]
pub struct FeatureContribution {
    pub feature: AffinityFeature,
    pub similarity: Option<f32>,
    pub weight: f32,
}

/// The full, transparent decomposition of one pair's affinity.
#[derive(Clone, Debug)]
pub struct AffinityBreakdown {
    /// Per-feature contributions, in [`AffinityFeature::ALL`] order.
    pub contributions: [FeatureContribution; AffinityFeature::ALL.len()],
    /// Weighted mean over the *present* features (the raw masked sum).
    pub affinity: f32,
    /// Share of total possible weight that actually voted, in `[0, 1]`.
    pub coverage: f32,
    /// `affinity · coverage + NEUTRAL_PRIOR · (1 − coverage)`.
    pub final_affinity: f32,
}

/// Compute the affinity of candidate `cand` as a continuation of
/// `seed`. Returns `None` in the degenerate case where the two tracks
/// share no perceptual features. The picker then uses a neutral prior.
pub fn compute_affinity(
    index: Option<&SmartShuffleIndex>,
    seed: &Track,
    cand: &Track,
) -> Option<AffinityBreakdown> {
    Reference::new(index, seed).affinity(cand)
}

impl<'a> Reference<'a> {
    pub(crate) fn affinity(&mut self, cand: &'a Track) -> Option<AffinityBreakdown> {
        let mut shared_weight = 0.0_f32;
        let mut weighted_sum = 0.0_f32;

        let contributions = AffinityFeature::ALL.map(|feature| {
            let weight = feature.weight();
            let similarity = self.similarity(feature, cand);
            if let Some(value) = similarity {
                shared_weight += weight;
                weighted_sum += weight * value;
            }
            FeatureContribution {
                feature,
                similarity,
                weight,
            }
        });

        if shared_weight <= 0.0 {
            return None;
        }

        let affinity = weighted_sum / shared_weight;
        let coverage = (shared_weight / total_affinity_weight()).clamp(0.0, 1.0);
        let final_affinity = affinity * coverage + NEUTRAL_PRIOR * (1.0 - coverage);

        Some(AffinityBreakdown {
            contributions,
            affinity,
            coverage,
            final_affinity,
        })
    }
}

#[cfg(test)]
mod tests {
    use sustain_domain::{
        Bpm, MusicalKey, PlayStatistics, Rating, Track, TrackId, TrackLocation, TrackMetadata,
        TrackRelativePath,
    };

    use super::{NEUTRAL_PRIOR, compute_affinity, total_affinity_weight};

    fn track(id: i64, metadata: TrackMetadata) -> Track {
        Track {
            id: TrackId::new(id).expect("valid id"),
            location: TrackLocation::available(
                TrackRelativePath::new(format!("t/{id}.flac")).expect("relative path"),
            ),
            metadata,
            rating: Rating::unrated(),
            checked: true,
            statistics: PlayStatistics::default(),
            file_size_bytes: None,
            has_embedded_artwork: None,
            file_modified_at: None,
        }
    }

    #[test]
    fn no_shared_feature_yields_none() {
        // Seed has only a genre; candidate has only a BPM → no feature
        // present on both sides.
        let seed = track(
            1,
            TrackMetadata {
                genre: Some("Rock".to_owned()),
                ..TrackMetadata::default()
            },
        );
        let cand = track(
            2,
            TrackMetadata {
                bpm: Bpm::from_whole(120),
                ..TrackMetadata::default()
            },
        );
        assert!(compute_affinity(None, &seed, &cand).is_none());
    }

    #[test]
    fn thin_evidence_is_pulled_toward_the_neutral_prior() {
        // Both share only genre (perfect match). Coverage is low, so
        // even a perfect single-feature score lands well below 1.0 and
        // above the neutral prior.
        let seed = track(
            1,
            TrackMetadata {
                genre: Some("Shoegaze".to_owned()),
                ..TrackMetadata::default()
            },
        );
        let cand = track(
            2,
            TrackMetadata {
                genre: Some("Shoegaze".to_owned()),
                ..TrackMetadata::default()
            },
        );
        let breakdown = compute_affinity(None, &seed, &cand).expect("shared genre");
        assert!(
            (breakdown.affinity - 1.0).abs() < 1e-6,
            "perfect raw affinity"
        );
        assert!(breakdown.coverage < 0.3, "single feature → low coverage");
        assert!(
            breakdown.final_affinity > NEUTRAL_PRIOR && breakdown.final_affinity < 1.0,
            "blended toward but above neutral: {}",
            breakdown.final_affinity
        );
    }

    #[test]
    fn richer_agreement_scores_higher_than_thin_agreement() {
        let base = TrackMetadata {
            genre: Some("House".to_owned()),
            bpm: Bpm::from_whole(124),
            key: Some(MusicalKey::AMinor),
            year: Some(2014),
            ..TrackMetadata::default()
        };
        let seed = track(1, base.clone());
        let rich_match = track(2, base);
        let thin_match = track(
            3,
            TrackMetadata {
                genre: Some("House".to_owned()),
                ..TrackMetadata::default()
            },
        );
        let rich = compute_affinity(None, &seed, &rich_match)
            .expect("rich match shares features")
            .final_affinity;
        let thin = compute_affinity(None, &seed, &thin_match)
            .expect("thin match shares genre")
            .final_affinity;
        assert!(
            rich > thin,
            "more agreeing features should win: {rich} vs {thin}"
        );
    }

    #[test]
    fn total_weight_matches_the_feature_table() {
        // Guards against a feature being added to ALL without a weight
        // (or vice versa): the sum must equal the documented constants
        // (§10), in trace order.
        let expected = 1.40 // loudness
            + 1.10 // genre
            + 1.10 // tempo
            + 1.00 // onset density
            + 0.80 // brightness
            + 0.70 // grouping
            + 0.60 // key
            + 0.60 // tonalness
            + 0.60 // year
            + 0.50 // low-band variation
            + 0.50 // date added
            + 0.40 // dynamic range (LRA)
            + 0.30 // composer
            + 1.20 // duration
            + 0.20 // same artist
            + 0.15; // same album-artist
        assert!((total_affinity_weight() - expected).abs() < 1e-6);
    }
}
