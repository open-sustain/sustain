// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! The next-track picker scores both the immediate transition and the
//! fit with the opening track, then samples from the best candidates:
//!
//! ```text
//! 1. eligibility guards   → can Y follow X at all? (hard prune)
//! 2. perceptual affinity  → how well does Y continue X and the opening?
//! 3. candidate priors     → small standalone nudges (rating)
//! 4. candidate penalties  → fatigue / anti-repetition / anti-clump
//!                ↓
//!     bounded pool → temperature sampling → full debug log
//! ```
//!
//! The opening track guides a run without limiting eligibility.
//! Only the current track sets the loudness guard, so the listener
//! can move gradually to a very different sound.
//!
//! The picker is deterministic by construction (§14): it seeds its
//! sampler from the inputs — seed track, recent history, schema
//! version, exploration mode — never the wall clock, so the
//! `SUSTAIN_LOG_SMART_SHUFFLE=1` trace is reproducible after the fact.
//! Folding recent history into the seed means the same seed yields
//! different (but reproducible) picks as the session evolves.

use std::collections::HashSet;
use std::time::SystemTime;

use sustain_domain::{RepeatMode, SmartShuffleEntropy, Track, TrackId, compare_optional_text};

use crate::affinity::{AffinityFeature, NEUTRAL_PRIOR, Reference, compute_affinity};
use crate::index::{INDEX_SCHEMA_VERSION, SmartShuffleIndex};
use crate::rng::SplitMix64;

/// Read-only inputs the runtime hands the picker for one transition.
/// `candidates` is the source queue's pool (the runtime has already
/// dropped unavailable files); `played_history` is this session's
/// played tracks, **most-recent-last**. The first sets the opening style,
/// the last few space out artists and titles, and all inform repetition.
pub struct PickContext<'a> {
    pub seed: &'a Track,
    pub candidates: &'a [&'a Track],
    pub played_history: &'a [&'a Track],
    /// Only Repeat All permits a fresh pick from the played history.
    /// Repeat One replays the current track before consulting the picker.
    pub repeat_mode: RepeatMode,
    pub entropy: SmartShuffleEntropy,
    pub now: SystemTime,
}

/// The chosen track plus how it was scored.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PickedTrack {
    pub track_id: TrackId,
    pub mode: PickMode,
}

/// Whether the winning candidate was scored by the perceptual metric
/// (it shared at least one feature with the seed) or fell back to the
/// neutral prior (it shared none, so it was drawn essentially at
/// random for this pick — §5's degenerate policy).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PickMode {
    Perceptual,
    Fallback,
}

// --- Candidate-side prior / penalty constants (§6.4, §10) -------------------

/// Recency half-life: a track played this long ago carries half of its
/// peak fatigue penalty. The penalty decays smoothly toward zero so
/// every track eventually becomes fully eligible again — without this,
/// a long session's tail goes random once the unplayed set drains.
const RECENCY_HALF_LIFE_SECS: f32 = 45.0 * 60.0;

/// Score weight of the recency/fatigue penalty. Strong: a just-played
/// track is pushed well below fresh candidates.
const RECENCY_PENALTY_WEIGHT: f32 = 1.0;

/// A recent *skip* counts as fatigue too, but more softly than a play.
const SKIP_FATIGUE_FACTOR: f32 = 0.5;

/// Repeat All penalty for a candidate already played in this queue.
/// Distinct from recency (which is time-decayed and survives
/// restarts): this is the "do not loop within the session" guard, and
/// it does not wait for the play-count threshold to register.
const SESSION_REPEAT_PENALTY: f32 = 0.6;

/// Damp A/B/A alternation and alternate credits for the same title.
/// Soft penalties leave single-artist queues playable.
const RECENT_MATCH_PENALTIES: [f32; 5] = [0.15, 0.11, 0.08, 0.06, 0.04];

/// Anti-album-walk-back: a small penalty for a candidate on the seed's
/// own album. Same-album affinity is deliberately neutral (§6.3) and
/// here mildly negative — mechanically wandering back into the seed's
/// album during a *library-wide* shuffle is the failure mode, not the
/// goal. If the listener wanted the album, they would play the album.
const SAME_ALBUM_PENALTY: f32 = 0.10;

/// Asymmetric loudness guard, ascent half (§7): a candidate whose
/// short-term loudness *peak* sits more than this many LUFS above the
/// seed's is excluded outright — going from a quiet master into a
/// brickwalled one *startles*, and no genre/tempo match should rescue
/// it (a guard, not a weight, so the Exploration slider cannot override
/// it). Keyed off short-term max, not integrated LUFS, because the
/// jarring boundary is the loud peak, not the whole-track average.
const LOUDNESS_GUARD_ASCENT_LUFS: f32 = 8.0;

/// Asymmetric loudness guard, descent half (§7): going *down* in
/// loudness is a natural breakdown the ear forgives, so the quiet
/// direction is tolerated far further than the loud one before the
/// transition is excluded.
const LOUDNESS_GUARD_DESCENT_LUFS: f32 = 14.0;

/// Hard cap on how many top candidates the debug logger prints.
const DEBUG_TOP_K: usize = 6;

/// Each preset controls how far a run can wander from its opening,
/// how many candidates compete, and how much their score gaps matter.
struct Exploration {
    /// Pool size as a fraction of the eligible candidate count…
    pool_fraction: f32,
    /// …clamped to at least this many…
    pool_floor: usize,
    /// …and at most this many.
    pool_cap: usize,
    /// Softmax temperature: higher = flatter sampling within the pool.
    temperature: f32,
    opening_weight: f32,
}

impl Exploration {
    fn for_entropy(entropy: SmartShuffleEntropy) -> Self {
        // A 0.06 lead gives about 11:1 odds in Focused, 3:1 in
        // Balanced and 1.65:1 in Adventurous.
        match entropy {
            SmartShuffleEntropy::Focused => Self {
                pool_fraction: 0.01,
                pool_floor: 8,
                pool_cap: 50,
                temperature: 0.025,
                opening_weight: 1.0,
            },
            SmartShuffleEntropy::Balanced => Self {
                pool_fraction: 0.05,
                pool_floor: 20,
                pool_cap: 200,
                temperature: 0.055,
                opening_weight: 0.5,
            },
            SmartShuffleEntropy::Adventurous => Self {
                pool_fraction: 0.15,
                pool_floor: 40,
                pool_cap: 600,
                temperature: 0.12,
                opening_weight: 0.0,
            },
        }
    }

    /// The history includes the opening track. Its influence halves
    /// after twelve transitions while the current pair keeps full weight.
    fn opening_strength(&self, history_len: usize) -> f32 {
        let steps = history_len.saturating_sub(1);
        self.opening_weight / (1.0 + steps as f32 / 12.0)
    }

    /// Pool size for `eligible` survivors, clamped to the floor/cap and
    /// never larger than the eligible set itself.
    fn pool_size(&self, eligible: usize) -> usize {
        let target = (self.pool_fraction * eligible as f32).round() as usize;
        target
            .clamp(self.pool_floor, self.pool_cap)
            .min(eligible)
            .max(1)
    }
}

/// Per-candidate score terms. Keep the 16-feature breakdown off the heap.
struct Scored<'a> {
    track: &'a Track,
    affinity: Option<f32>,
    opening_fit: f32,
    rating_prior: f32,
    recency_penalty: f32,
    recent_match_penalty: f32,
    album_penalty: f32,
    session_penalty: f32,
    score: f32,
}

/// Choose the next track to follow `context.seed`. Returns `None` only
/// when there is genuinely nothing to pick (no eligible candidate).
/// The optional [`PickDebug`] is populated only when
/// `SUSTAIN_LOG_SMART_SHUFFLE=1` is set.
pub fn pick_next_track(
    index: Option<&SmartShuffleIndex>,
    context: PickContext<'_>,
) -> Option<(PickedTrack, Option<PickDebug>)> {
    // The runtime has already removed unavailable and excluded tracks.
    // Apply repetition and loudness guards before forming the pool.
    let played_ids: HashSet<TrackId> = context.played_history.iter().map(|t| t.id).collect();
    let exploration = Exploration::for_entropy(context.entropy);
    let mut current = Reference::new(index, context.seed);
    let start = context
        .played_history
        .first()
        .copied()
        .unwrap_or(context.seed);
    let mut opening = Reference::new(index, start);
    let strength = exploration.opening_strength(context.played_history.len());

    let mut scored: Vec<Scored<'_>> = context
        .candidates
        .iter()
        .filter(|cand| cand.id != context.seed.id)
        .filter(|cand| context.repeat_mode == RepeatMode::All || !played_ids.contains(&cand.id))
        .filter(|cand| passes_loudness_guard(index, context.seed, cand))
        .map(|cand| {
            score_candidate(
                &context,
                cand,
                &played_ids,
                &mut current,
                &mut opening,
                strength,
            )
        })
        .collect();

    if scored.is_empty() {
        return None;
    }

    // Deterministic ordering: by score desc, ties broken by track id so
    // the pool boundary and the debug log are reproducible.
    let rank = |a: &Scored<'_>, b: &Scored<'_>| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.track.id.get().cmp(&b.track.id.get()))
    };
    let pool_size = exploration.pool_size(scored.len());
    // Only the pool can be sampled. Keep its exact rank order for the trace.
    scored.select_nth_unstable_by(pool_size - 1, rank);
    scored[..pool_size].sort_unstable_by(rank);
    let pool = &scored[..pool_size];

    // Sample within the pool.
    let mut rng = SplitMix64::new(sampler_seed(&context, context.entropy));
    let (chosen_index, probabilities) = softmax_sample(pool, exploration.temperature, &mut rng);
    let chosen = &pool[chosen_index];

    let mode = match chosen.affinity {
        Some(_) => PickMode::Perceptual,
        None => PickMode::Fallback,
    };

    let debug = std::env::var_os("SUSTAIN_LOG_SMART_SHUFFLE")
        .filter(|value| value == "1")
        .map(|_| {
            build_debug(
                index,
                context.seed,
                start.id,
                pool,
                &probabilities,
                chosen_index,
            )
        });

    Some((
        PickedTrack {
            track_id: chosen.track.id,
            mode,
        },
        debug,
    ))
}

/// Give the opening style and energy a voice without pinning a run
/// to the same album, artist, key or release year. Missing measurements
/// contribute zero, just like a neutral match.
fn opening_fit<'a>(opening: &mut Reference<'a>, cand: &'a Track, strength: f32) -> f32 {
    use AffinityFeature::{Brightness, Genre, Loudness, OnsetDensity, Tempo};
    if strength == 0.0 {
        return 0.0;
    }
    // An unknown genre offers no evidence of a shared style. Only
    // reward an actual overlap, so a blank tag cannot act as a bridge.
    let mut fit = 0.18 * opening.similarity(Genre, cand).unwrap_or_default();
    for (feature, weight) in [
        (Tempo, 0.07),
        (Loudness, 0.09),
        (OnsetDensity, 0.05),
        (Brightness, 0.05),
    ] {
        if let Some(value) = opening.similarity(feature, cand) {
            fit += weight * (value - NEUTRAL_PRIOR);
        }
    }
    fit * strength
}

fn score_candidate<'a>(
    context: &PickContext<'a>,
    cand: &'a Track,
    played_ids: &HashSet<TrackId>,
    current: &mut Reference<'a>,
    opening: &mut Reference<'a>,
    strength: f32,
) -> Scored<'a> {
    // Step 2 — perceptual affinity. A candidate sharing no feature with
    // the seed has no affinity; it sits at the neutral prior so it can
    // still be drawn (especially in Adventurous) without dominating.
    let affinity = current.affinity(cand).map(|a| a.final_affinity);
    let affinity_value = affinity.unwrap_or(NEUTRAL_PRIOR);

    // Step 3 — candidate prior.
    let rating_prior = rating_prior(cand);

    // Step 4 — candidate penalties.
    let recency_penalty = RECENCY_PENALTY_WEIGHT * recency_fatigue(cand, context.now);
    let session_penalty = if played_ids.contains(&cand.id) {
        SESSION_REPEAT_PENALTY
    } else {
        0.0
    };
    let recent_match_penalty = recent_match_penalty(context.played_history, cand);
    let album_penalty = same_album_penalty(context.seed, cand);

    let opening_fit = opening_fit(opening, cand, strength);
    let score = affinity_value + opening_fit + rating_prior
        - recency_penalty
        - session_penalty
        - recent_match_penalty
        - album_penalty;

    Scored {
        track: cand,
        affinity,
        opening_fit,
        rating_prior,
        recency_penalty,
        recent_match_penalty,
        album_penalty,
        session_penalty,
        score,
    }
}

/// Small additive nudge toward higher-rated candidates, applied after
/// the pairwise distance (§6.4). "Same rating as the seed" is
/// meaningless — a 5★ punk track is not a good follow to a 5★ ambient
/// one *because* they share a rating — so rating nudges, never
/// decides. Unrated (0★) is "not judged," not "bad", so it is never
/// penalised.
fn rating_prior(cand: &Track) -> f32 {
    match cand.rating.stars() {
        1 => -0.04,
        2 => -0.02,
        4 => 0.03,
        5 => 0.06,
        // 0 (unrated) and 3 (neutral) → no nudge.
        _ => 0.0,
    }
}

/// Smooth recency/fatigue penalty in `[0, 1]`. Driven by whichever is
/// more recent of `last_played_at` / `last_skipped_at`, with skips
/// counting more softly than plays. Exponential decay so a track
/// played five minutes ago is strongly demoted, an hour ago partly,
/// three hours ago essentially neutral.
fn recency_fatigue(cand: &Track, now: SystemTime) -> f32 {
    let played = cand
        .statistics
        .last_played_at
        .map(|at| decay(at, now))
        .unwrap_or(0.0);
    let skipped = cand
        .statistics
        .last_skipped_at
        .map(|at| SKIP_FATIGUE_FACTOR * decay(at, now))
        .unwrap_or(0.0);
    played.max(skipped)
}

fn decay(event: SystemTime, now: SystemTime) -> f32 {
    let Ok(elapsed) = now.duration_since(event) else {
        // Clock went backwards (suspend/resume) — treat as "just now".
        return 1.0;
    };
    let time_constant = RECENCY_HALF_LIFE_SECS / std::f32::consts::LN_2;
    (-elapsed.as_secs_f32() / time_constant).exp()
}

fn recent_match_penalty(history: &[&Track], cand: &Track) -> f32 {
    let matches = |a: Option<&str>, b: Option<&str>| match (a, b) {
        (Some(a), Some(b)) => !a.trim().is_empty() && a.trim().eq_ignore_ascii_case(b.trim()),
        _ => false,
    };
    history
        .iter()
        .rev()
        .zip(RECENT_MATCH_PENALTIES)
        .find_map(|(track, penalty)| {
            let recent = &track.metadata;
            let next = &cand.metadata;
            (matches(recent.artist.as_deref(), next.artist.as_deref())
                || matches(recent.title.as_deref(), next.title.as_deref()))
            .then_some(penalty)
        })
        .unwrap_or(0.0)
}

fn same_album_penalty(seed: &Track, cand: &Track) -> f32 {
    match (
        seed.metadata.album.as_deref(),
        cand.metadata.album.as_deref(),
    ) {
        (Some(seed_album), Some(cand_album))
            if !seed_album.trim().is_empty()
                && compare_optional_text(Some(seed_album), Some(cand_album)).is_eq() =>
        {
            SAME_ALBUM_PENALTY
        }
        _ => 0.0,
    }
}

/// The asymmetric loudness guard (§7): may `cand` follow `seed` at all?
/// Compares the two tracks' short-term loudness *peaks* — the boundary
/// the ear actually hits — and excludes a jump that is too loud upward
/// (the startle case) or implausibly far downward. Degrades gracefully:
/// with no index, or when either track lacks acoustics, the guard
/// cannot evaluate and so never excludes (a hole is not a signal, §5).
fn passes_loudness_guard(index: Option<&SmartShuffleIndex>, seed: &Track, cand: &Track) -> bool {
    let Some(index) = index else {
        return true;
    };
    let (Some(seed_a), Some(cand_a)) = (index.acoustics(seed.id), index.acoustics(cand.id)) else {
        return true;
    };
    let delta = cand_a.short_term_lufs_max - seed_a.short_term_lufs_max;
    (-LOUDNESS_GUARD_DESCENT_LUFS..=LOUDNESS_GUARD_ASCENT_LUFS).contains(&delta)
}

/// Softmax-sample one candidate from the pool, returning its index and
/// the full probability vector (for the debug log). Numerically stable
/// (subtract the max before `exp`). Falls back to a uniform draw if the
/// distribution degenerates.
fn softmax_sample(
    pool: &[Scored<'_>],
    temperature: f32,
    rng: &mut SplitMix64,
) -> (usize, Vec<f32>) {
    let temperature = temperature.max(1e-3);
    let max_score = pool
        .iter()
        .map(|c| c.score)
        .fold(f32::NEG_INFINITY, f32::max);
    let weights: Vec<f32> = pool
        .iter()
        .map(|c| ((c.score - max_score) / temperature).exp())
        .collect();
    let total: f32 = weights.iter().sum();
    if !total.is_finite() || total <= 0.0 {
        let index = rng.next_bounded(pool.len());
        let uniform = 1.0 / pool.len() as f32;
        return (index, vec![uniform; pool.len()]);
    }
    let probabilities: Vec<f32> = weights.iter().map(|w| w / total).collect();
    let pick = rng.next_unit_interval();
    let mut cumulative = 0.0;
    for (index, probability) in probabilities.iter().enumerate() {
        cumulative += probability;
        if pick <= cumulative {
            return (index, probabilities);
        }
    }
    (pool.len() - 1, probabilities)
}

/// Deterministic sampler seed: folds the seed track id, the recent
/// history (length plus the trailing ids), the exploration mode, and
/// the index schema version. Reproducible, but evolves with the
/// session so the same seed does not play the same successor forever.
fn sampler_seed(context: &PickContext<'_>, entropy: SmartShuffleEntropy) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut mix = |value: u64| {
        hash ^= value;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    };
    mix(context.seed.id.get().unsigned_abs());
    mix(context.played_history.len() as u64);
    // The trailing few history ids — enough to evolve the seed without
    // walking the whole (possibly long) history each pick.
    for track in context.played_history.iter().rev().take(8) {
        mix(track.id.get().unsigned_abs());
    }
    mix(entropy as u64);
    mix(u64::from(INDEX_SCHEMA_VERSION));
    hash
}

// --- Debug trace (§14) ------------------------------------------------------

/// Per-candidate breakdown retained for the `SUSTAIN_LOG_SMART_SHUFFLE`
/// trace. Mirrors the picker's internal `Scored`, plus the pool rank
/// and sample probability.
#[derive(Clone, Debug)]
pub struct PickDebugEntry {
    pub track_id: TrackId,
    pub contributions: Vec<(AffinityFeature, Option<f32>)>,
    pub affinity: Option<f32>,
    pub coverage: Option<f32>,
    pub final_affinity: f32,
    pub opening_fit: f32,
    pub rating_prior: f32,
    pub recency_penalty: f32,
    pub recent_match_penalty: f32,
    pub album_penalty: f32,
    pub session_penalty: f32,
    pub total_score: f32,
    /// 1-based rank within the bounded pool.
    pub pool_rank: usize,
    pub sample_prob: f32,
    /// Whether this is the candidate that was ultimately chosen.
    pub chosen: bool,
}

/// Top candidates with their score breakdown, ordered by score; always
/// includes the chosen candidate, appended last when it ranks below the
/// top sample.
#[derive(Clone, Debug)]
pub struct PickDebug {
    pub seed_track_id: TrackId,
    pub opening_track_id: TrackId,
    pub entries: Vec<PickDebugEntry>,
}

/// Reconstruct the full breakdown only for the logged candidates. All
/// other candidates need just their final affinity during selection.
fn build_debug(
    index: Option<&SmartShuffleIndex>,
    seed: &Track,
    opening_track_id: TrackId,
    scored: &[Scored<'_>],
    probabilities: &[f32],
    chosen_rank: usize,
) -> PickDebug {
    let top = 0..scored.len().min(DEBUG_TOP_K);
    let chosen_below_top = (!top.contains(&chosen_rank)).then_some(chosen_rank);
    let entries = top
        .chain(chosen_below_top)
        .filter_map(|rank| scored.get(rank).map(|entry| (rank, entry)))
        .map(|(rank, entry)| {
            let breakdown = compute_affinity(index, seed, entry.track);
            PickDebugEntry {
                track_id: entry.track.id,
                contributions: breakdown
                    .as_ref()
                    .map(|b| {
                        b.contributions
                            .iter()
                            .map(|c| (c.feature, c.similarity))
                            .collect()
                    })
                    .unwrap_or_default(),
                affinity: breakdown.as_ref().map(|b| b.affinity),
                coverage: breakdown.as_ref().map(|b| b.coverage),
                final_affinity: entry.affinity.unwrap_or(NEUTRAL_PRIOR),
                opening_fit: entry.opening_fit,
                rating_prior: entry.rating_prior,
                recency_penalty: entry.recency_penalty,
                recent_match_penalty: entry.recent_match_penalty,
                album_penalty: entry.album_penalty,
                session_penalty: entry.session_penalty,
                total_score: entry.score,
                pool_rank: rank + 1,
                sample_prob: probabilities[rank],
                chosen: rank == chosen_rank,
            }
        })
        .collect();
    PickDebug {
        seed_track_id: seed.id,
        opening_track_id,
        entries,
    }
}

/// Format a [`PickDebug`] for stderr. The runtime supplies a
/// `track_label` closure so the picker stays ignorant of how a track
/// id renders as a human-readable name.
pub fn format_debug(debug: &PickDebug, track_label: impl Fn(TrackId) -> String) -> String {
    let mut lines = vec![format!(
        "[smart-shuffle] seed: {}  opening: {}",
        track_label(debug.seed_track_id),
        track_label(debug.opening_track_id)
    )];
    for entry in &debug.entries {
        let marker = if entry.chosen { "→" } else { " " };
        lines.push(format!(
            "{marker} candidate: {}",
            track_label(entry.track_id)
        ));
        for (feature, similarity) in &entry.contributions {
            match similarity {
                Some(value) => lines.push(format!(
                    "      {:<16} {:.2} · {:.2} = {:.3}",
                    feature.label(),
                    value,
                    feature.weight(),
                    value * feature.weight(),
                )),
                None => lines.push(format!("      {:<16} masked", feature.label())),
            }
        }
        match (entry.affinity, entry.coverage) {
            (Some(affinity), Some(coverage)) => lines.push(format!(
                "      affinity {:.3}  coverage {:.2}  → final {:.3}",
                affinity, coverage, entry.final_affinity
            )),
            _ => lines.push(format!(
                "      no shared feature → neutral prior {:.3}",
                entry.final_affinity
            )),
        }
        lines.push(format!(
            "      opening {:+.3}  rating {:+.3}  recency {:-.3}  recent {:-.3}  album {:-.3}  session {:-.3}",
            entry.opening_fit,
            entry.rating_prior,
            entry.recency_penalty,
            entry.recent_match_penalty,
            entry.album_penalty,
            entry.session_penalty,
        ));
        lines.push(format!(
            "      score {:+.3}  pool #{}  p={:.3}",
            entry.total_score, entry.pool_rank, entry.sample_prob
        ));
        if entry.chosen
            && let Some(reason) = leading_reason(entry)
        {
            lines.push(format!("      picked — {reason}"));
        }
    }
    lines.join("\n")
}

/// Name the single largest positive affinity contributor for the
/// one-line "why this track" summary.
fn leading_reason(entry: &PickDebugEntry) -> Option<String> {
    entry
        .contributions
        .iter()
        .filter_map(|(feature, similarity)| {
            similarity.map(|value| (feature, value * feature.weight()))
        })
        .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
        .map(|(feature, contribution)| format!("{} match (+{:.2})", feature.label(), contribution))
}

#[cfg(test)]
mod tests {
    use std::{
        collections::HashMap,
        time::{Duration, SystemTime},
    };

    use sustain_domain::{
        Bpm, PlayStatistics, Rating, RepeatMode, SmartShuffleEntropy, Track, TrackId,
        TrackLocation, TrackMetadata, TrackRelativePath,
    };

    use super::{
        DEBUG_TOP_K, PickContext, PickMode, SAME_ALBUM_PENALTY, Scored, build_debug,
        pick_next_track, same_album_penalty,
    };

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

    fn ctx<'a>(
        seed: &'a Track,
        candidates: &'a [&'a Track],
        history: &'a [&'a Track],
    ) -> PickContext<'a> {
        PickContext {
            seed,
            candidates,
            played_history: history,
            repeat_mode: RepeatMode::Off,
            entropy: SmartShuffleEntropy::Balanced,
            now: SystemTime::UNIX_EPOCH,
        }
    }

    fn on_album(id: i64, album: &str) -> Track {
        track(
            id,
            TrackMetadata {
                album: Some(album.to_owned()),
                ..TrackMetadata::default()
            },
        )
    }

    fn scored(track: &Track, score: f32) -> Scored<'_> {
        Scored {
            track,
            affinity: None,
            opening_fit: 0.0,
            rating_prior: 0.0,
            recency_penalty: 0.0,
            recent_match_penalty: 0.0,
            album_penalty: 0.0,
            session_penalty: 0.0,
            score,
        }
    }

    #[test]
    fn opening_influence_fades_and_depends_on_exploration() {
        let focused = super::Exploration::for_entropy(SmartShuffleEntropy::Focused);
        let balanced = super::Exploration::for_entropy(SmartShuffleEntropy::Balanced);
        let adventurous = super::Exploration::for_entropy(SmartShuffleEntropy::Adventurous);
        assert!(focused.opening_strength(1) > balanced.opening_strength(1));
        assert!(balanced.opening_strength(1) > 0.0);
        assert_eq!(adventurous.opening_strength(1), 0.0);
        assert!(focused.opening_strength(1) > focused.opening_strength(13));
        assert!(focused.opening_strength(13) > focused.opening_strength(41));
    }

    #[test]
    fn recent_artist_or_title_discourages_alternation_without_excluding_tracks() {
        let song = |id, artist: &str, title: &str| {
            track(
                id,
                TrackMetadata {
                    artist: Some(artist.into()),
                    title: Some(title.into()),
                    ..TrackMetadata::default()
                },
            )
        };
        let first = song(1, "North", "Lights");
        let other = song(2, "West", "Tide");
        let history = [&first, &other];
        let artist = song(3, "NORTH", "Harbour");
        let title = song(4, "East", "  lights");
        let recent = super::recent_match_penalty(&history, &artist);
        assert!(recent > 0.0);
        assert_eq!(super::recent_match_penalty(&history, &title), recent);
        assert!(super::recent_match_penalty(&[&first], &artist) > recent);
        assert_eq!(super::recent_match_penalty(&[&other; 6], &artist), 0.0);
        let (picked, _) =
            pick_next_track(None, ctx(&other, &[&artist], &history)).expect("only candidate");
        assert_eq!(picked.track_id, artist.id);
    }

    #[test]
    fn the_trace_always_includes_the_chosen_candidate() {
        let tracks: Vec<Track> = (1..=10)
            .map(|id| track(id, TrackMetadata::default()))
            .collect();
        let ranked: Vec<Scored<'_>> = tracks
            .iter()
            .enumerate()
            .map(|(rank, t)| scored(t, 1.0 - rank as f32 / 10.0))
            .collect();
        let probabilities = [0.1_f32; 10];
        let seed = track(99, TrackMetadata::default());

        let below = build_debug(None, &seed, seed.id, &ranked, &probabilities, 8);
        let ids: Vec<i64> = below.entries.iter().map(|e| e.track_id.get()).collect();
        assert_eq!(ids, [1, 2, 3, 4, 5, 6, 9]);
        let chosen: Vec<i64> = below
            .entries
            .iter()
            .filter(|e| e.chosen)
            .map(|e| e.track_id.get())
            .collect();
        assert_eq!(chosen, [9]);
        let last = below.entries.last().expect("chosen entry");
        assert_eq!(last.pool_rank, 9);
        assert_eq!(last.sample_prob, 0.1);

        let within = build_debug(None, &seed, seed.id, &ranked, &probabilities, 2);
        assert_eq!(within.entries.len(), DEBUG_TOP_K);
        assert!(within.entries[2].chosen);
        assert_eq!(within.entries.iter().filter(|e| e.chosen).count(), 1);
    }

    #[test]
    fn the_same_album_is_recognised_whatever_its_case_or_accent_spelling() {
        let seed = on_album(1, "D\u{e9}j\u{e0} Vu");
        for same in ["D\u{c9}J\u{c0} VU ", "De\u{301}ja\u{300} Vu"] {
            assert_eq!(
                same_album_penalty(&seed, &on_album(2, same)),
                SAME_ALBUM_PENALTY,
                "{same:?}"
            );
        }
        assert_eq!(same_album_penalty(&seed, &on_album(2, "Deja Vu")), 0.0);
        assert_eq!(same_album_penalty(&on_album(1, " "), &on_album(2, "")), 0.0);
    }

    #[test]
    fn returns_none_without_candidates() {
        let seed = track(1, TrackMetadata::default());
        assert!(pick_next_track(None, ctx(&seed, &[], &[&seed])).is_none());
    }

    #[test]
    fn never_picks_the_seed() {
        let seed = track(
            1,
            TrackMetadata {
                genre: Some("Rock".to_owned()),
                ..TrackMetadata::default()
            },
        );
        let other = track(
            2,
            TrackMetadata {
                genre: Some("Rock".to_owned()),
                ..TrackMetadata::default()
            },
        );
        let candidates = [&seed, &other];
        let (pick, _) = pick_next_track(None, ctx(&seed, &candidates, &[&seed])).expect("pick");
        assert_eq!(pick.track_id, other.id);
    }

    #[test]
    fn is_deterministic_for_identical_inputs() {
        let seed = track(
            7,
            TrackMetadata {
                genre: Some("House".to_owned()),
                bpm: Bpm::from_whole(124),
                ..TrackMetadata::default()
            },
        );
        let pool: Vec<Track> = (1..=40)
            .map(|i| {
                track(
                    i,
                    TrackMetadata {
                        genre: Some(if i % 2 == 0 { "House" } else { "Folk" }.to_owned()),
                        bpm: Bpm::from_whole(if i % 2 == 0 { 126 } else { 90 }),
                        ..TrackMetadata::default()
                    },
                )
            })
            .collect();
        let refs: Vec<&Track> = pool.iter().collect();
        let history = [&seed];
        let first = pick_next_track(None, ctx(&seed, &refs, &history))
            .expect("first")
            .0;
        let second = pick_next_track(None, ctx(&seed, &refs, &history))
            .expect("second")
            .0;
        assert_eq!(first.track_id, second.track_id);
    }

    /// How often each track is picked after each of `seeds`, one pick
    /// per seed: the sampler is deterministic per seed, so a property of
    /// its distribution is read over many seeds rather than off one draw.
    fn pick_counts(
        seeds: &[Track],
        candidates: &[&Track],
        entropy: SmartShuffleEntropy,
        now: SystemTime,
    ) -> HashMap<TrackId, usize> {
        let mut counts = HashMap::new();
        for seed in seeds {
            let history = [seed];
            let context = PickContext {
                entropy,
                now,
                ..ctx(seed, candidates, &history)
            };
            let (pick, _) = pick_next_track(None, context).expect("pick");
            *counts.entry(pick.track_id).or_insert(0) += 1;
        }
        counts
    }

    #[test]
    fn focused_mode_prefers_the_strongest_continuation() {
        // A clearly-best match (same genre + tempo) among many poor ones
        // is picked more often than any of them under Focused sampling.
        let seeds: Vec<Track> = (1_000..1_200)
            .map(|id| {
                track(
                    id,
                    TrackMetadata {
                        genre: Some("Ambient".to_owned()),
                        bpm: Bpm::from_whole(80),
                        ..TrackMetadata::default()
                    },
                )
            })
            .collect();
        let best = track(
            200,
            TrackMetadata {
                genre: Some("Ambient".to_owned()),
                bpm: Bpm::from_whole(80),
                ..TrackMetadata::default()
            },
        );
        let mut candidates: Vec<Track> = vec![best.clone()];
        for i in 0..30 {
            candidates.push(track(
                i + 1,
                TrackMetadata {
                    genre: Some("Speedcore".to_owned()),
                    bpm: Bpm::from_whole(220),
                    ..TrackMetadata::default()
                },
            ));
        }
        let refs: Vec<&Track> = candidates.iter().collect();
        let counts = pick_counts(
            &seeds,
            &refs,
            SmartShuffleEntropy::Focused,
            SystemTime::UNIX_EPOCH,
        );

        let best_count = counts.get(&best.id).copied().unwrap_or(0);
        assert!(
            counts
                .iter()
                .all(|(id, count)| *id == best.id || *count < best_count),
            "{counts:?}"
        );
        // Every candidate's metadata compares with the seed's.
        let history = [&seeds[0]];
        let context = PickContext {
            entropy: SmartShuffleEntropy::Focused,
            ..ctx(&seeds[0], &refs, &history)
        };
        let (pick, _) = pick_next_track(None, context).expect("pick");
        assert_eq!(pick.mode, PickMode::Perceptual);
    }

    #[test]
    fn recently_played_tracks_are_demoted() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(3 * 60 * 60);
        let seeds: Vec<Track> = (1_000..1_200)
            .map(|id| {
                track(
                    id,
                    TrackMetadata {
                        genre: Some("Rock".to_owned()),
                        ..TrackMetadata::default()
                    },
                )
            })
            .collect();
        // Two identical candidates; one was played one minute ago.
        let fresh = track(
            2,
            TrackMetadata {
                genre: Some("Rock".to_owned()),
                ..TrackMetadata::default()
            },
        );
        let mut stale = track(
            3,
            TrackMetadata {
                genre: Some("Rock".to_owned()),
                ..TrackMetadata::default()
            },
        );
        stale.statistics.last_played_at = Some(now - Duration::from_secs(60));
        let counts = pick_counts(&seeds, &[&fresh, &stale], SmartShuffleEntropy::Focused, now);

        let picked = |track: &Track| counts.get(&track.id).copied().unwrap_or(0);
        assert!(
            picked(&stale) * 5 <= picked(&fresh),
            "the just-played track should be demoted: {counts:?}"
        );
    }
}
