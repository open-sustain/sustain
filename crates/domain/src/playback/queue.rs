// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

use std::collections::HashSet;

use crate::{PlaylistFolderId, PlaylistId, PlaylistItem, SmartPlaylistId, TrackId};

use super::{PlayableId, PlaybackOptions, RepeatMode, ShuffleMode, shuffle::shuffled_track_ids};

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum PlaybackQueueSource {
    #[default]
    Library,
    Album,
    /// An artist's albums, as the Artists view lists them.
    Artist,
    Playlist(PlaylistId),
    SmartPlaylist(SmartPlaylistId),
    /// The tracks of every playlist and smart playlist nested in a folder.
    PlaylistFolder(PlaylistFolderId),
    /// The tracks of the list `within` that match the normalized search
    /// `query`. Each search is its own list: another query, or the same
    /// query over another list, is another source.
    SearchResults {
        within: Box<PlaybackQueueSource>,
        query: String,
    },
    /// The Duplicates view's candidate groups.
    Duplicates,
    /// The History view's logged plays, latest first.
    History,
    /// The tracks of the audio CD being played.
    AudioCd,
}

impl PlaybackQueueSource {
    /// The source naming a sidebar playlist, smart playlist or folder.
    pub fn of_playlist_item(item: PlaylistItem) -> Self {
        match item {
            PlaylistItem::Playlist(playlist_id) => Self::Playlist(playlist_id),
            PlaylistItem::SmartPlaylist(smart_playlist_id) => {
                Self::SmartPlaylist(smart_playlist_id)
            }
            PlaylistItem::Folder(folder_id) => Self::PlaylistFolder(folder_id),
        }
    }

    /// True for queue sources where Smart Shuffle is meaningful — a
    /// stable library-scale corpus where engagement signals carry across
    /// sessions. Smart is silently downgraded to pure random for ad-hoc
    /// sources (Album / Artist / SmartPlaylist / PlaylistFolder / SearchResults /
    /// Duplicates / History / AudioCd) where
    /// the candidate pool is intentionally narrow and the user is
    /// signalling an explicit listening context, not asking for discovery.
    pub fn supports_smart_shuffle(&self) -> bool {
        matches!(self, Self::Library | Self::Playlist(_))
    }
}

/// Describes the queue the runtime should build when starting playback at a
/// specific track. The activation source (UI view, MPRIS, ...) decides:
/// the runtime never reaches for "all library tracks" by default; it does
/// only what the request asks for.
///
/// `ordered_track_ids` is the source in the order the user sees it — the
/// view's current sort — so playback without shuffle continues down the
/// list as displayed. Track ids that don't resolve to a playable library
/// track are silently dropped so the queue never tries to play missing
/// entries. A track the list shows more than once — a replay in History, a
/// playlist holding it twice — is queued once, at its first place: the
/// queue finds the playing track by its id.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlaybackQueueRequest {
    pub source: PlaybackQueueSource,
    pub ordered_track_ids: Vec<TrackId>,
}

/// Snapshot of the queue's internal layout — Eager precomputes the
/// full play order at construction (pure shuffle's Fisher-Yates, or
/// the identity ordering when shuffle is off); Lazy keeps an
/// `played_history` stack with a cursor, with new continuation tracks
/// chosen on demand by an externally-supplied Smart Shuffle picker.
///
/// Both variants share `ordered_track_ids` (the source-of-truth pool)
/// and `current_track_id`; their `next_track_id` / `previous_track_id`
/// implementations diverge because Lazy has browser-style
/// back/forward semantics over `played_history` rather than a fixed
/// total ordering.
#[derive(Clone, Debug, Eq, PartialEq)]
enum PlaybackQueueLayout {
    Eager {
        play_order: Vec<PlaybackQueueEntry>,
    },
    Lazy {
        /// Tracks chosen so far by the smart-shuffle picker, seeded by
        /// an explicit play, or spliced in by Enqueue Next / Last, in
        /// the order they will be played.
        played_history: Vec<PlaybackQueueEntry>,
        /// Index into `played_history` of the currently-playing
        /// track. Stepping back via Previous decrements `cursor`
        /// (no new pick); stepping past the tail triggers a new
        /// pick which is appended.
        cursor: usize,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlaybackQueue {
    source: PlaybackQueueSource,
    ordered_track_ids: Vec<PlayableId>,
    layout: PlaybackQueueLayout,
    current_track_id: Option<PlayableId>,
    options: PlaybackOptions,
    /// The tracks a shuffle passes over. They play in order, when played
    /// by name and when queued by hand; a shuffled playthrough leaves
    /// them out.
    skipped_when_shuffling: HashSet<PlayableId>,
}

/// Why a realised queue entry will play. Curated entries were explicitly
/// requested through Play Next / Add to Queue; continuation entries come
/// from the source playthrough (library, album, playlist, ...).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PlaybackQueueEntryKind {
    Curated,
    Continuation,
}

/// One track in the realised play order. The origin is part of the queue
/// model rather than a UI guess: Add to Queue, bounded continuation previews,
/// drag-to-reorder and eviction all need the same distinction.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PlaybackQueueEntry {
    track_id: PlayableId,
    kind: PlaybackQueueEntryKind,
}

impl PlaybackQueueEntry {
    fn continuation(track_id: PlayableId) -> Self {
        Self {
            track_id,
            kind: PlaybackQueueEntryKind::Continuation,
        }
    }

    fn curated(track_id: PlayableId) -> Self {
        Self {
            track_id,
            kind: PlaybackQueueEntryKind::Curated,
        }
    }

    pub fn track_id(self) -> PlayableId {
        self.track_id
    }

    pub fn kind(self) -> PlaybackQueueEntryKind {
        self.kind
    }

    pub fn is_curated(self) -> bool {
        self.kind == PlaybackQueueEntryKind::Curated
    }
}

/// Read-only view onto a Lazy queue's pick context. Returned by
/// [`PlaybackQueue::lazy_pick_context`]; the caller (the runtime)
/// hands this to its Smart Shuffle picker, which scores the
/// candidate pool against the seed and the in-session history,
/// then writes the chosen track back via
/// [`PlaybackQueue::lazy_append_pick`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LazyPickContext<'a> {
    pub seed_track_id: PlayableId,
    pub candidate_pool: &'a [PlayableId],
    /// The tracks of the pool a shuffle passes over: not to be picked.
    pub skipped_when_shuffling: &'a HashSet<PlayableId>,
    pub played_history: Vec<PlayableId>,
}

impl PlaybackQueue {
    pub fn new(
        source: PlaybackQueueSource,
        ordered_track_ids: Vec<PlayableId>,
        current_track_id: PlayableId,
        options: PlaybackOptions,
        shuffle_seed: u64,
    ) -> Self {
        let ordered_track_ids = first_occurrences(ordered_track_ids);
        let current_track_id = ordered_track_ids
            .contains(&current_track_id)
            .then_some(current_track_id);
        let skipped_when_shuffling = HashSet::new();
        let layout = build_layout(
            &ordered_track_ids,
            current_track_id,
            &[],
            &skipped_when_shuffling,
            effective_shuffle_mode(options.shuffle_mode, &source),
            shuffle_seed,
        );

        Self {
            source,
            ordered_track_ids,
            layout,
            current_track_id,
            options,
            skipped_when_shuffling,
        }
    }

    pub fn empty(options: PlaybackOptions) -> Self {
        Self {
            source: PlaybackQueueSource::Library,
            ordered_track_ids: Vec::new(),
            layout: PlaybackQueueLayout::Eager {
                play_order: Vec::new(),
            },
            current_track_id: None,
            options,
            skipped_when_shuffling: HashSet::new(),
        }
    }

    /// Name the tracks a shuffle passes over. A Pure shuffle already
    /// rolled drops the ones among its upcoming tracks, keeping the
    /// current track and what was queued by hand, and reaches a track no
    /// longer passed over after the tracks it has rolled. Smart Shuffle
    /// picks on demand, so it simply stops picking them.
    pub fn set_tracks_skipped_when_shuffling(&mut self, track_ids: HashSet<PlayableId>) {
        let previous = std::mem::replace(&mut self.skipped_when_shuffling, track_ids);
        if effective_shuffle_mode(self.options.shuffle_mode, &self.source) != ShuffleMode::Pure {
            return;
        }
        let skipped = &self.skipped_when_shuffling;
        let returning: Vec<PlayableId> = self
            .ordered_track_ids
            .iter()
            .copied()
            .filter(|track_id| previous.contains(track_id) && !skipped.contains(track_id))
            .collect();
        let newly_skipped: HashSet<PlayableId> = skipped.difference(&previous).copied().collect();
        self.remove_upcoming(|entry| {
            !entry.is_curated() && newly_skipped.contains(&entry.track_id)
        });
        if let PlaybackQueueLayout::Eager { play_order } = &mut self.layout {
            let queued: HashSet<PlayableId> =
                play_order.iter().map(|entry| entry.track_id).collect();
            play_order.extend(
                returning
                    .into_iter()
                    .filter(|track_id| !queued.contains(track_id))
                    .map(PlaybackQueueEntry::continuation),
            );
        }
    }

    pub fn source(&self) -> &PlaybackQueueSource {
        &self.source
    }

    pub fn ordered_track_ids(&self) -> &[PlayableId] {
        &self.ordered_track_ids
    }

    /// The realised playback sequence — for Eager layouts this is the
    /// precomputed Fisher-Yates order (or the identity order when
    /// shuffle is off); for Lazy layouts it is the prefix of tracks the
    /// smart-shuffle picker has selected so far (`played_history`),
    /// which grows as the user advances.
    ///
    /// This allocates because the internal sequence also records whether
    /// each entry is curated or source continuation. It is intended for
    /// diagnostics and tests; UI code should use [`Self::upcoming_preview`]
    /// so a library-scale continuation never becomes a widget model.
    pub fn play_order_track_ids(&self) -> Vec<PlayableId> {
        match &self.layout {
            PlaybackQueueLayout::Eager { play_order } => {
                play_order.iter().map(|entry| entry.track_id).collect()
            }
            PlaybackQueueLayout::Lazy { played_history, .. } => {
                played_history.iter().map(|entry| entry.track_id).collect()
            }
        }
    }

    pub fn current_track_id(&self) -> Option<PlayableId> {
        self.current_track_id
    }

    pub fn options(&self) -> PlaybackOptions {
        self.options
    }

    /// Advance to the next mode in the tri-state cycle
    /// (`Off → Pure → Smart → Off`), preserving the current track and
    /// rebuilding the layout to match the new mode. The seed is only
    /// consulted when the new mode is Pure; Lazy layouts derive their
    /// per-pick randomness inside the picker, not from this seed.
    pub fn cycle_shuffle_mode(&mut self, shuffle_seed: u64) {
        self.options = self.options.with_shuffle_cycled();
        self.rebuild_layout(shuffle_seed);
    }

    /// Explicitly set the shuffle mode (used by source-specific
    /// Play / Shuffle controls that don't want to consult the
    /// transport's current state). No-op when the requested mode is
    /// already active.
    pub fn set_shuffle_mode(&mut self, shuffle_mode: ShuffleMode, shuffle_seed: u64) {
        if self.options.shuffle_mode == shuffle_mode {
            return;
        }
        self.options = self.options.with_shuffle_mode(shuffle_mode);
        self.rebuild_layout(shuffle_seed);
    }

    pub fn cycle_repeat_mode(&mut self) {
        self.options = self.options.with_repeat_cycled();
    }

    pub fn set_repeat_mode(&mut self, repeat_mode: RepeatMode) {
        self.options.repeat_mode = repeat_mode;
    }

    /// The track the user steps forward to from the current one. Eager
    /// layouts return the precomputed neighbour; Lazy layouts return the
    /// already-picked-but-not-yet-played track at `cursor + 1`, or
    /// `None` when the picker has not been consulted yet — in which
    /// case the caller checks [`Self::needs_lazy_pick`] and calls the
    /// picker to extend the history. Repeat One does not hold a step on
    /// the current track: it only replays a track that ends by itself
    /// (see [`Self::repeated_track_id`]).
    pub fn next_track_id(&self) -> Option<PlayableId> {
        self.adjacent_track_id(TrackStep::Next)
    }

    /// The track the user steps back to from the current one.
    pub fn previous_track_id(&self) -> Option<PlayableId> {
        self.adjacent_track_id(TrackStep::Previous)
    }

    /// The track to play again when the current one ends by itself:
    /// the current track under Repeat One, otherwise `None`, and the
    /// continuation is [`Self::next_track_id`].
    pub fn repeated_track_id(&self) -> Option<PlayableId> {
        (self.options.repeat_mode == RepeatMode::One)
            .then_some(self.current_track_id)
            .flatten()
    }

    /// Whether continuation tracks are selected on demand by Smart Shuffle
    /// rather than materialised ahead of time. UI surfaces use this semantic
    /// query instead of inspecting the saved shuffle preference: ad-hoc
    /// sources can preserve `ShuffleMode::Smart` while intentionally using
    /// an eager Pure layout.
    pub fn uses_lazy_continuation(&self) -> bool {
        matches!(&self.layout, PlaybackQueueLayout::Lazy { .. })
    }

    /// True when the queue is in Lazy layout, has no already-picked
    /// successor for the current track, and has at least one
    /// candidate to pick from. Eager layouts always return `false`.
    pub fn needs_lazy_pick(&self) -> bool {
        match &self.layout {
            PlaybackQueueLayout::Eager { .. } => false,
            PlaybackQueueLayout::Lazy {
                played_history,
                cursor,
            } => {
                // Already-picked successor available — no fresh pick needed.
                if cursor + 1 < played_history.len() {
                    return false;
                }
                // A pick can only happen if we have a seed (current track)
                // and at least one candidate in the underlying pool.
                self.current_track_id.is_some() && !self.ordered_track_ids.is_empty()
            }
        }
    }

    /// Build the read-only context the runtime's Smart Shuffle picker
    /// consults to choose a track. `None` for Eager layouts or when
    /// there is no seed to anchor a pick.
    pub fn lazy_pick_context(&self) -> Option<LazyPickContext<'_>> {
        let PlaybackQueueLayout::Lazy { played_history, .. } = &self.layout else {
            return None;
        };
        let seed_track_id = self.current_track_id?;
        Some(LazyPickContext {
            seed_track_id,
            candidate_pool: &self.ordered_track_ids,
            skipped_when_shuffling: &self.skipped_when_shuffling,
            played_history: played_history.iter().map(|entry| entry.track_id).collect(),
        })
    }

    /// Append the picker's chosen track to the Lazy queue's history,
    /// directly after the current cursor position. `move_to_track`
    /// then advances the cursor onto the appended entry when playback
    /// of it actually begins. Returns `false` when the layout is not
    /// Lazy, the track is not in `ordered_track_ids`, or there is no
    /// current track to anchor against — every one of those is a
    /// programming error in the caller, not a runtime condition.
    pub fn lazy_append_pick(&mut self, track_id: PlayableId) -> bool {
        if !self.ordered_track_ids.contains(&track_id) {
            return false;
        }
        let PlaybackQueueLayout::Lazy {
            played_history,
            cursor,
        } = &mut self.layout
        else {
            return false;
        };
        // The runtime only asks for a lazy pick at the realised tail:
        // explicitly queued tracks always drain first.
        let insertion = (*cursor).saturating_add(1).min(played_history.len());
        played_history.insert(insertion, PlaybackQueueEntry::continuation(track_id));
        true
    }

    pub fn move_to_track(&mut self, track_id: PlayableId) -> bool {
        if !self.ordered_track_ids.contains(&track_id) && !self.contains_realised_track(track_id) {
            return false;
        }

        self.current_track_id = Some(track_id);
        match &mut self.layout {
            PlaybackQueueLayout::Eager { .. } => {}
            PlaybackQueueLayout::Lazy {
                played_history,
                cursor,
            } => {
                // Walk the history for the target. Found → cursor jumps
                // to it (covers Previous, repeated Next replays). Not
                // found → the user clicked a track outside the picked
                // sequence (explicit library activation); fold it in by
                // truncating any speculative future picks and pushing
                // the new selection as the head of a fresh sub-sequence.
                // Nearest first: the next entry (Next), the current one
                // (a replay stays where it is), the previous one (Previous).
                let at = |index: usize| {
                    played_history
                        .get(index)
                        .filter(|entry| entry.track_id == track_id)
                        .map(|_| index)
                };
                let adjacent = at(cursor.saturating_add(1))
                    .or_else(|| at(*cursor))
                    .or_else(|| cursor.checked_sub(1).and_then(at));
                if let Some(index) = adjacent.or_else(|| {
                    played_history
                        .iter()
                        .rposition(|entry| entry.track_id == track_id)
                }) {
                    *cursor = index;
                } else {
                    played_history.truncate(cursor.saturating_add(1));
                    played_history.push(PlaybackQueueEntry::continuation(track_id));
                    *cursor = played_history.len() - 1;
                }
            }
        }
        true
    }

    pub fn replace_ordered_track_ids(
        &mut self,
        ordered_track_ids: Vec<PlayableId>,
        available_track_ids: &[PlayableId],
        shuffle_seed: u64,
    ) {
        let current_track_id = self
            .current_track_id
            .filter(|track_id| available_track_ids.contains(track_id));
        let curated = self
            .upcoming_entries()
            .iter()
            .filter(|entry| entry.is_curated() && available_track_ids.contains(&entry.track_id))
            .map(|entry| entry.track_id)
            .collect::<Vec<_>>();
        self.ordered_track_ids = first_occurrences(ordered_track_ids);
        self.current_track_id = current_track_id;
        self.layout = build_layout(
            &self.ordered_track_ids,
            self.current_track_id,
            &curated,
            &self.skipped_when_shuffling,
            effective_shuffle_mode(self.options.shuffle_mode, &self.source),
            shuffle_seed,
        );
    }

    /// Replace the source playthrough while preserving still-playable
    /// curated Up Next entries. Used when a browsing context widens, such
    /// as clearing a search filter during playback.
    pub fn replace_source(
        &mut self,
        source: PlaybackQueueSource,
        ordered_track_ids: Vec<PlayableId>,
        available_track_ids: &[PlayableId],
        shuffle_seed: u64,
    ) {
        self.source = source;
        self.replace_ordered_track_ids(ordered_track_ids, available_track_ids, shuffle_seed);
    }

    /// Adopt the order the list that defined the queue now shows — the
    /// user re-sorted it. The tracks the list shows trade places among the
    /// positions they hold in the source playthrough, taking the list's
    /// order; source tracks the list no longer shows (a smart playlist's
    /// membership moved on) keep their positions, and listed tracks the
    /// source lacks are ignored.
    ///
    /// Unshuffled playback continues from the current track in the new
    /// order, curated Up Next entries first. A shuffled play order stays
    /// as rolled: the new order is what playback follows once shuffle is
    /// turned off.
    pub fn reorder_source(&mut self, listed_track_ids: &[PlayableId]) {
        // The listed tracks the source holds, in the list's order.
        let held: HashSet<PlayableId> = self.ordered_track_ids.iter().copied().collect();
        let listed = first_occurrences(
            listed_track_ids
                .iter()
                .copied()
                .filter(|track_id| held.contains(track_id))
                .collect(),
        );
        // Their positions in the source, filled in the list's order.
        let listed_set: HashSet<PlayableId> = listed.iter().copied().collect();
        let mut listed = listed.into_iter();
        for track_id in &mut self.ordered_track_ids {
            if listed_set.contains(track_id)
                && let Some(listed_track_id) = listed.next()
            {
                *track_id = listed_track_id;
            }
        }
        if effective_shuffle_mode(self.options.shuffle_mode, &self.source) == ShuffleMode::Off {
            self.layout = PlaybackQueueLayout::Eager {
                play_order: eager_play_order(
                    self.ordered_track_ids.clone(),
                    self.current_track_id,
                    &self.upcoming_curated_track_ids(),
                ),
            };
        }
    }

    /// Add tracks that joined the source — a track imported into the
    /// library, a playlist entry whose file came back — after the rest
    /// of the source playthrough, leaving everything already queued in
    /// place. A shuffled play order reaches them after the tracks it has
    /// already rolled, but for the ones a shuffle passes over; a track
    /// already queued — curated into Up Next — is not queued twice.
    pub fn append_to_source(&mut self, track_ids: &[PlayableId]) {
        self.ordered_track_ids.extend_from_slice(track_ids);
        let shuffled =
            effective_shuffle_mode(self.options.shuffle_mode, &self.source) != ShuffleMode::Off;
        let skipped = &self.skipped_when_shuffling;
        match &mut self.layout {
            PlaybackQueueLayout::Eager { play_order } => {
                let queued: HashSet<PlayableId> =
                    play_order.iter().map(|entry| entry.track_id).collect();
                play_order.extend(
                    track_ids
                        .iter()
                        .copied()
                        .filter(|track_id| !queued.contains(track_id))
                        .filter(|track_id| !(shuffled && skipped.contains(track_id)))
                        .map(PlaybackQueueEntry::continuation),
                );
            }
            // The picker draws from the source pool, which now holds them.
            PlaybackQueueLayout::Lazy { .. } => {}
        }
    }

    /// Every track the queue refers to: the source pool, the current
    /// track, and the realised play order with its curated entries.
    /// Tracks may repeat.
    pub fn track_ids(&self) -> impl Iterator<Item = PlayableId> + '_ {
        let realised = match &self.layout {
            PlaybackQueueLayout::Eager { play_order } => play_order,
            PlaybackQueueLayout::Lazy { played_history, .. } => played_history,
        };
        self.ordered_track_ids
            .iter()
            .copied()
            .chain(self.current_track_id)
            .chain(realised.iter().map(|entry| entry.track_id))
    }

    /// Drop `track_ids` from the queue — tracks that left the library.
    pub fn remove_tracks(&mut self, track_ids: &HashSet<PlayableId>) {
        self.ordered_track_ids
            .retain(|candidate| !track_ids.contains(candidate));
        if self
            .current_track_id
            .is_some_and(|current| track_ids.contains(&current))
        {
            self.current_track_id = None;
        }
        match &mut self.layout {
            PlaybackQueueLayout::Eager { play_order } => {
                remove_entries(play_order, track_ids);
            }
            PlaybackQueueLayout::Lazy {
                played_history,
                cursor,
            } => {
                remove_entries_and_reanchor_cursor(played_history, cursor, track_ids);
            }
        }
    }

    /// Inserts the given tracks at the head of the curated Up Next region:
    /// immediately after the currently playing track and before every
    /// previously curated or source-continuation entry. Existing occurrences
    /// are moved rather than duplicated. The source pool remains intact.
    pub fn enqueue_after_current(&mut self, track_ids: &[PlayableId]) -> bool {
        let Some(current_track_id) = self.current_track_id else {
            return false;
        };

        let to_insert = queue_candidates(track_ids, current_track_id);
        if to_insert.is_empty() {
            return false;
        }
        let moved = to_insert.iter().copied().collect::<HashSet<_>>();

        match &mut self.layout {
            PlaybackQueueLayout::Eager { play_order } => {
                remove_entries(play_order, &moved);
                let Some(index) = entry_position(play_order, current_track_id) else {
                    return false;
                };
                insert_curated(play_order, index + 1, &to_insert);
            }
            PlaybackQueueLayout::Lazy {
                played_history,
                cursor,
            } => {
                remove_entries_and_reanchor_cursor(played_history, cursor, &moved);
                let insertion = cursor.saturating_add(1).min(played_history.len());
                insert_curated(played_history, insertion, &to_insert);
            }
        }

        true
    }

    /// Appends the given tracks to the curated Up Next region: after every
    /// explicitly queued track, but before source continuation. Existing
    /// occurrences are moved rather than duplicated. The source pool remains
    /// intact, so a library-scale continuation never swallows Add to Queue.
    pub fn enqueue_at_end(&mut self, track_ids: &[PlayableId]) -> bool {
        let Some(current_track_id) = self.current_track_id else {
            return false;
        };

        let to_append = queue_candidates(track_ids, current_track_id);
        if to_append.is_empty() {
            return false;
        }
        let moved = to_append.iter().copied().collect::<HashSet<_>>();

        match &mut self.layout {
            PlaybackQueueLayout::Eager { play_order } => {
                remove_entries(play_order, &moved);
                let Some(current) = entry_position(play_order, current_track_id) else {
                    return false;
                };
                let insertion = curated_tail(play_order, current + 1);
                insert_curated(play_order, insertion, &to_append);
            }
            PlaybackQueueLayout::Lazy {
                played_history,
                cursor,
            } => {
                remove_entries_and_reanchor_cursor(played_history, cursor, &moved);
                let insertion = curated_tail(played_history, cursor.saturating_add(1));
                insert_curated(played_history, insertion, &to_append);
            }
        }

        true
    }

    /// The tracks queued to play after the current one, in play order.
    ///
    /// For Eager layouts this is the realised play order after the
    /// current track's position; for Lazy (Smart Shuffle) layouts it is
    /// the already-picked / explicitly-enqueued tail after the cursor,
    /// which is usually empty because Smart Shuffle decides successors on
    /// demand. Empty when nothing is playing. The returned list is the queue's
    /// *content* — repeat-mode wrapping is a playback behaviour layered on
    /// top by [`Self::next_track_id`], not part of the upcoming list.
    pub fn upcoming_track_ids(&self) -> Vec<PlayableId> {
        self.upcoming_entries()
            .iter()
            .map(|entry| entry.track_id)
            .collect()
    }

    /// Whether `track_id` is currently scheduled after the playing track.
    /// Used by queue-popover activation to reject stale row clicks without
    /// rebuilding or otherwise mutating the queue.
    pub fn contains_upcoming_track(&self, track_id: PlayableId) -> bool {
        self.upcoming_entries()
            .iter()
            .any(|entry| entry.track_id == track_id)
    }

    /// Bounded UI projection: every explicit Up Next entry followed by at
    /// most `continuation_limit` source-playthrough entries. The internal
    /// playback order may contain the whole library; popovers never need it.
    pub fn upcoming_preview(&self, continuation_limit: usize) -> Vec<PlaybackQueueEntry> {
        let mut remaining_continuation = continuation_limit;
        self.upcoming_entries()
            .iter()
            .copied()
            .filter(|entry| {
                if entry.is_curated() {
                    return true;
                }
                let include = remaining_continuation > 0;
                remaining_continuation = remaining_continuation.saturating_sub(1);
                include
            })
            .collect()
    }

    /// Bounded UI projection of the entries behind the current track,
    /// nearest first: the tracks Previous steps back to, press after
    /// press. At most `limit` of them.
    pub fn previous_preview(&self, limit: usize) -> Vec<PlayableId> {
        let Some(current) = self.current_index() else {
            return Vec::new();
        };
        self.realised_entries()[..current]
            .iter()
            .rev()
            .take(limit)
            .map(|entry| entry.track_id)
            .collect()
    }

    /// The track `steps` entries behind the current one, 1 being the one
    /// Previous steps back to.
    pub fn track_behind(&self, steps: usize) -> Option<PlayableId> {
        let index = self.current_index()?.checked_sub(steps)?;
        (steps > 0).then(|| self.realised_entries()[index].track_id)
    }

    /// Step back `steps` entries in the realised order, to the track
    /// [`Self::track_behind`] names. By position rather than by track: a
    /// Smart Shuffle history can hold a track more than once, and each
    /// occurrence is its own place to go back to. Returns `false`, with
    /// nothing moved, when fewer entries lie behind.
    pub fn move_back(&mut self, steps: usize) -> bool {
        let Some(track_id) = self.track_behind(steps) else {
            return false;
        };
        self.current_track_id = Some(track_id);
        if let PlaybackQueueLayout::Lazy { cursor, .. } = &mut self.layout {
            *cursor -= steps;
        }
        true
    }

    /// Remove a single upcoming track from the realised play order,
    /// preserving the rest of it and the shuffle seed. The source pool
    /// keeps the track: a continuation track taken out is skipped in this
    /// play order only, and is back when the order is next laid out — a
    /// shuffle change, the queue cleared, the list played again.
    ///
    /// Refuses to remove the currently playing track, and only acts on a
    /// track that is actually upcoming (not already-played history, not
    /// absent), so it can never corrupt the cursor or the played prefix.
    /// Returns `true` when a track was removed.
    pub fn remove_from_queue(&mut self, track_id: PlayableId) -> bool {
        self.remove_upcoming(|entry| entry.track_id == track_id)
    }

    /// Remove the upcoming entries `leaves` picks from the realised play
    /// order. Everything up to the current track stays, so the cursor and
    /// the played prefix — what Previous steps back through — are never
    /// touched. Returns `true` when an entry was removed.
    fn remove_upcoming(&mut self, leaves: impl Fn(&PlaybackQueueEntry) -> bool) -> bool {
        let Some(start) = self.upcoming_start() else {
            return false;
        };
        let order = match &mut self.layout {
            PlaybackQueueLayout::Eager { play_order } => play_order,
            PlaybackQueueLayout::Lazy { played_history, .. } => played_history,
        };
        let before = order.len();
        let kept: Vec<_> = order
            .drain(start..)
            .filter(|entry| !leaves(entry))
            .collect();
        order.extend(kept);
        order.len() != before
    }

    /// Forget the hand-made Up Next region, leaving the current track as
    /// it is: the source playthrough continues as if nothing had been
    /// queued. Tracks queued from outside the source leave; tracks of the
    /// source — queued, or moved up by a drag together with the tracks
    /// they passed — keep playing as part of it. Unshuffled, they return to
    /// their places in the source, whose order is laid out again; a
    /// shuffled order has no place to return them to, so they stay where
    /// they are, ahead of the rest. Smart Shuffle picks from the source on
    /// demand, so there the queued tracks simply leave.
    ///
    /// Returns `true` when Up Next held a queued track.
    pub fn clear_curated(&mut self) -> bool {
        if self.upcoming_curated_track_ids().is_empty() {
            return false;
        }
        let Some(start) = self.upcoming_start() else {
            return false;
        };
        let shuffled =
            effective_shuffle_mode(self.options.shuffle_mode, &self.source) != ShuffleMode::Off;
        match &mut self.layout {
            PlaybackQueueLayout::Eager { play_order } if shuffled => {
                // A queued track goes back to the shuffle it was taken
                // from, unless that shuffle passes over it.
                let shuffled_source: HashSet<PlayableId> = self
                    .ordered_track_ids
                    .iter()
                    .filter(|track_id| !self.skipped_when_shuffling.contains(track_id))
                    .copied()
                    .collect();
                let upcoming = play_order.split_off(start);
                play_order.extend(
                    upcoming
                        .into_iter()
                        .filter(|entry| {
                            !entry.is_curated() || shuffled_source.contains(&entry.track_id)
                        })
                        .map(|entry| PlaybackQueueEntry::continuation(entry.track_id)),
                );
            }
            PlaybackQueueLayout::Eager { play_order } => {
                *play_order =
                    eager_play_order(self.ordered_track_ids.clone(), self.current_track_id, &[]);
            }
            PlaybackQueueLayout::Lazy { .. } => {
                self.remove_upcoming(|entry| entry.is_curated());
            }
        }
        true
    }

    /// Move one upcoming track so it plays immediately before
    /// (`place_after == false`) or after (`place_after == true`) another
    /// upcoming track, then make every upcoming track down to the moved one
    /// part of Up Next: what the user lined up by hand keeps its order
    /// whatever the source does later. A continuation track dragged up thus
    /// leaves the source playthrough, taking the tracks it passes with it.
    /// Edits only the realised play order — the source pool's membership is
    /// unchanged — so no shuffle re-roll happens.
    ///
    /// No-op (returns `false`) when the two tracks are the same or either is
    /// not upcoming. Backs the queue view's drag-to-reorder.
    pub fn move_within_queue(
        &mut self,
        track_id: PlayableId,
        target_track_id: PlayableId,
        place_after: bool,
    ) -> bool {
        if track_id == target_track_id {
            return false;
        }
        let Some(start) = self.upcoming_start() else {
            return false;
        };
        let upcoming = match &mut self.layout {
            PlaybackQueueLayout::Eager { play_order } => &mut play_order[start..],
            PlaybackQueueLayout::Lazy { played_history, .. } => &mut played_history[start..],
        };
        let (Some(from), Some(target)) = (
            entry_position(upcoming, track_id),
            entry_position(upcoming, target_track_id),
        ) else {
            return false;
        };
        // The slot the moved entry lands in, counted once it has left its own.
        let to = target - usize::from(from < target) + usize::from(place_after);
        if from < to {
            upcoming[from..=to].rotate_left(1);
        } else {
            upcoming[to..=from].rotate_right(1);
        }
        for entry in &mut upcoming[..=to] {
            entry.kind = PlaybackQueueEntryKind::Curated;
        }
        true
    }

    fn adjacent_track_id(&self, step: TrackStep) -> Option<PlayableId> {
        let current_track_id = self.current_track_id?;
        match &self.layout {
            PlaybackQueueLayout::Eager { play_order } => {
                let current_index = play_order
                    .iter()
                    .position(|entry| entry.track_id == current_track_id)?;
                let adjacent_index = match step {
                    TrackStep::Previous => current_index.checked_sub(1),
                    TrackStep::Next => current_index.checked_add(1),
                };

                match adjacent_index.and_then(|index| play_order.get(index).copied()) {
                    Some(entry) => Some(entry.track_id),
                    None if self.options.repeat_mode == RepeatMode::All => match step {
                        TrackStep::Previous => play_order.last().map(|entry| entry.track_id),
                        TrackStep::Next => play_order.first().map(|entry| entry.track_id),
                    },
                    None => None,
                }
            }
            PlaybackQueueLayout::Lazy {
                played_history,
                cursor,
            } => {
                let adjacent_index = match step {
                    TrackStep::Previous => cursor.checked_sub(1),
                    TrackStep::Next => cursor.checked_add(1),
                };
                match adjacent_index.and_then(|index| played_history.get(index).copied()) {
                    Some(entry) => Some(entry.track_id),
                    None if self.options.repeat_mode == RepeatMode::All => match step {
                        // Lazy + RepeatAll wraps to the ends of the
                        // *already-played* history. A fresh forward
                        // pick triggered by Next at the tail goes
                        // through `needs_lazy_pick` instead — Repeat
                        // All is only reached here when no candidate
                        // remains to pick, which is the natural wrap
                        // condition.
                        TrackStep::Previous => played_history.last().map(|entry| entry.track_id),
                        TrackStep::Next => played_history.first().map(|entry| entry.track_id),
                    },
                    None => None,
                }
            }
        }
    }

    fn rebuild_layout(&mut self, shuffle_seed: u64) {
        self.layout = build_layout(
            &self.ordered_track_ids,
            self.current_track_id,
            &self.upcoming_curated_track_ids(),
            &self.skipped_when_shuffling,
            effective_shuffle_mode(self.options.shuffle_mode, &self.source),
            shuffle_seed,
        );
    }

    fn upcoming_curated_track_ids(&self) -> Vec<PlayableId> {
        self.upcoming_entries()
            .iter()
            .filter(|entry| entry.is_curated())
            .map(|entry| entry.track_id)
            .collect()
    }

    fn contains_realised_track(&self, track_id: PlayableId) -> bool {
        match &self.layout {
            PlaybackQueueLayout::Eager { play_order } => {
                play_order.iter().any(|entry| entry.track_id == track_id)
            }
            PlaybackQueueLayout::Lazy { played_history, .. } => played_history
                .iter()
                .any(|entry| entry.track_id == track_id),
        }
    }

    fn upcoming_entries(&self) -> &[PlaybackQueueEntry] {
        let Some(start) = self.upcoming_start() else {
            return &[];
        };
        &self.realised_entries()[start..]
    }

    /// The realised play order: what was played, the current track, and
    /// what is laid out to follow.
    fn realised_entries(&self) -> &[PlaybackQueueEntry] {
        match &self.layout {
            PlaybackQueueLayout::Eager { play_order } => play_order,
            PlaybackQueueLayout::Lazy { played_history, .. } => played_history,
        }
    }

    /// Where the upcoming entries start in the realised order; `None` when
    /// nothing plays.
    fn upcoming_start(&self) -> Option<usize> {
        let current_track_id = self.current_track_id?;
        match &self.layout {
            PlaybackQueueLayout::Eager { play_order } => play_order
                .iter()
                .position(|entry| entry.track_id == current_track_id)
                .map(|index| index + 1),
            PlaybackQueueLayout::Lazy {
                played_history,
                cursor,
            } => Some(cursor.saturating_add(1).min(played_history.len())),
        }
    }

    /// Where the current track sits in the realised order; `None` when
    /// nothing plays.
    fn current_index(&self) -> Option<usize> {
        self.upcoming_start()?
            .checked_sub(1)
            .filter(|index| *index < self.realised_entries().len())
    }
}

impl Default for PlaybackQueue {
    fn default() -> Self {
        Self::empty(PlaybackOptions::default())
    }
}

#[derive(Clone, Copy)]
enum TrackStep {
    Previous,
    Next,
}

/// The actual shuffle mode the layout should honour, which downgrades
/// Smart to Pure for queue sources that do not support it (Album,
/// SmartPlaylist, SearchResults, Duplicates). The user's stored intent — the
/// `ShuffleMode` on `PlaybackOptions` — is preserved as-is; this is
/// only the projection used when laying out the playback sequence.
fn effective_shuffle_mode(mode: ShuffleMode, source: &PlaybackQueueSource) -> ShuffleMode {
    if matches!(mode, ShuffleMode::Smart) && !source.supports_smart_shuffle() {
        ShuffleMode::Pure
    } else {
        mode
    }
}

fn build_layout(
    ordered_track_ids: &[PlayableId],
    current_track_id: Option<PlayableId>,
    curated_track_ids: &[PlayableId],
    skipped_when_shuffling: &HashSet<PlayableId>,
    effective_mode: ShuffleMode,
    shuffle_seed: u64,
) -> PlaybackQueueLayout {
    match effective_mode {
        ShuffleMode::Off => PlaybackQueueLayout::Eager {
            play_order: eager_play_order(
                ordered_track_ids.to_vec(),
                current_track_id,
                curated_track_ids,
            ),
        },
        ShuffleMode::Pure => PlaybackQueueLayout::Eager {
            play_order: eager_play_order(
                build_pure_play_order(
                    ordered_track_ids,
                    current_track_id,
                    skipped_when_shuffling,
                    shuffle_seed,
                ),
                current_track_id,
                curated_track_ids,
            ),
        },
        ShuffleMode::Smart => PlaybackQueueLayout::Lazy {
            played_history: current_track_id
                .map(PlaybackQueueEntry::continuation)
                .into_iter()
                .chain(
                    curated_track_ids
                        .iter()
                        .copied()
                        .filter(|id| Some(*id) != current_track_id)
                        .map(PlaybackQueueEntry::curated),
                )
                .collect(),
            cursor: 0,
        },
    }
}

fn eager_play_order(
    mut continuation_track_ids: Vec<PlayableId>,
    current_track_id: Option<PlayableId>,
    curated_track_ids: &[PlayableId],
) -> Vec<PlaybackQueueEntry> {
    continuation_track_ids
        .retain(|id| Some(*id) == current_track_id || !curated_track_ids.contains(id));
    let mut play_order: Vec<_> = continuation_track_ids
        .into_iter()
        .map(PlaybackQueueEntry::continuation)
        .collect();
    if let Some(current_track_id) = current_track_id {
        let current = match entry_position(&play_order, current_track_id) {
            Some(index) => index,
            None => {
                play_order.insert(0, PlaybackQueueEntry::continuation(current_track_id));
                0
            }
        };
        insert_curated(&mut play_order, current + 1, curated_track_ids);
    }
    play_order
}

/// `track_ids` with each track kept at its first place only.
fn first_occurrences(mut track_ids: Vec<PlayableId>) -> Vec<PlayableId> {
    let mut seen = HashSet::with_capacity(track_ids.len());
    track_ids.retain(|track_id| seen.insert(*track_id));
    track_ids
}

fn queue_candidates(track_ids: &[PlayableId], current_track_id: PlayableId) -> Vec<PlayableId> {
    let mut seen = HashSet::with_capacity(track_ids.len());
    track_ids
        .iter()
        .copied()
        .filter(|track_id| *track_id != current_track_id && seen.insert(*track_id))
        .collect()
}

fn insert_curated(order: &mut Vec<PlaybackQueueEntry>, insertion: usize, track_ids: &[PlayableId]) {
    order.splice(
        insertion..insertion,
        track_ids.iter().copied().map(PlaybackQueueEntry::curated),
    );
}

fn remove_entries(order: &mut Vec<PlaybackQueueEntry>, track_ids: &HashSet<PlayableId>) {
    order.retain(|entry| !track_ids.contains(&entry.track_id));
}

fn remove_entries_and_reanchor_cursor(
    order: &mut Vec<PlaybackQueueEntry>,
    cursor: &mut usize,
    track_ids: &HashSet<PlayableId>,
) {
    let removed_before_cursor = order
        .iter()
        .take(*cursor)
        .filter(|entry| track_ids.contains(&entry.track_id))
        .count();
    remove_entries(order, track_ids);
    *cursor = cursor
        .saturating_sub(removed_before_cursor)
        .min(order.len().saturating_sub(1));
}

fn entry_position(order: &[PlaybackQueueEntry], track_id: PlayableId) -> Option<usize> {
    order.iter().position(|entry| entry.track_id == track_id)
}

fn curated_tail(order: &[PlaybackQueueEntry], start: usize) -> usize {
    order
        .iter()
        .skip(start)
        .take_while(|entry| entry.is_curated())
        .count()
        + start
}

/// The source shuffled, starting at the current track. The tracks a
/// shuffle passes over are left out, but for the current one: it was
/// asked for.
fn build_pure_play_order(
    ordered_track_ids: &[PlayableId],
    current_track_id: Option<PlayableId>,
    skipped_when_shuffling: &HashSet<PlayableId>,
    shuffle_seed: u64,
) -> Vec<PlayableId> {
    let shuffled: Vec<PlayableId> = ordered_track_ids
        .iter()
        .copied()
        .filter(|track_id| {
            Some(*track_id) == current_track_id || !skipped_when_shuffling.contains(track_id)
        })
        .collect();
    let mut track_ids = shuffled_track_ids(&shuffled, shuffle_seed);
    if let Some(current_track_id) = current_track_id
        && let Some(current_index) = track_ids
            .iter()
            .position(|track_id| *track_id == current_track_id)
    {
        track_ids.rotate_left(current_index);
    }
    track_ids
}

#[cfg(test)]
#[path = "queue_tests.rs"]
mod tests;
