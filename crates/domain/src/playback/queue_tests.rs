// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

use std::collections::HashSet;

use crate::{SmartPlaylistId, TrackId};

use super::{
    PlayableId, PlaybackOptions, PlaybackQueue, PlaybackQueueEntryKind, PlaybackQueueSource,
    RepeatMode, ShuffleMode, effective_shuffle_mode,
};

#[test]
fn playback_queue_advances_in_normal_order() {
    let queue = queue_with_options(track_id(2), PlaybackOptions::default());

    assert_eq!(queue.previous_track_id(), Some(track_id(1)));
    assert_eq!(queue.next_track_id(), Some(track_id(3)));
}

#[test]
fn playback_queue_stops_at_edges_when_repeat_is_off() {
    let first_queue = queue_with_options(track_id(1), PlaybackOptions::default());
    let last_queue = queue_with_options(track_id(3), PlaybackOptions::default());

    assert_eq!(first_queue.previous_track_id(), None);
    assert_eq!(last_queue.next_track_id(), None);
}

#[test]
fn playback_queue_wraps_at_edges_when_repeat_all_is_enabled() {
    let options = PlaybackOptions {
        shuffle_mode: ShuffleMode::Off,
        repeat_mode: RepeatMode::All,
    };
    let first_queue = queue_with_options(track_id(1), options);
    let last_queue = queue_with_options(track_id(3), options);

    assert_eq!(first_queue.previous_track_id(), Some(track_id(3)));
    assert_eq!(last_queue.next_track_id(), Some(track_id(1)));
}

/// Repeat One replays a track that ends by itself, while the user's
/// Next and Previous still step through the list, as in iTunes.
#[test]
fn playback_queue_repeats_only_a_track_that_ends_under_repeat_one() {
    let queue = queue_with_options(
        track_id(2),
        PlaybackOptions {
            shuffle_mode: ShuffleMode::Off,
            repeat_mode: RepeatMode::One,
        },
    );

    assert_eq!(queue.repeated_track_id(), Some(track_id(2)));
    assert_eq!(queue.previous_track_id(), Some(track_id(1)));
    assert_eq!(queue.next_track_id(), Some(track_id(3)));
}

#[test]
fn playback_queue_repeats_nothing_outside_repeat_one() {
    for repeat_mode in [RepeatMode::Off, RepeatMode::All] {
        let queue = queue_with_options(
            track_id(2),
            PlaybackOptions {
                shuffle_mode: ShuffleMode::Off,
                repeat_mode,
            },
        );
        assert_eq!(queue.repeated_track_id(), None, "{repeat_mode:?}");
    }
}

#[test]
fn playback_queue_uses_pure_shuffle_order_with_current_track_first() {
    let queue = queue_with_options(
        track_id(3),
        PlaybackOptions {
            shuffle_mode: ShuffleMode::Pure,
            repeat_mode: RepeatMode::Off,
        },
    );

    assert_eq!(queue.play_order_track_ids().first(), Some(&track_id(3)));
    assert_ne!(queue.play_order_track_ids(), queue.ordered_track_ids());
    assert_eq!(
        queue.next_track_id(),
        queue.play_order_track_ids().get(1).copied()
    );
}

#[test]
fn playback_queue_drops_missing_track_ids_when_order_is_replaced() {
    let mut queue = queue_with_options(track_id(2), PlaybackOptions::default());

    queue.replace_ordered_track_ids(
        vec![track_id(1), track_id(3)],
        &[track_id(1), track_id(3)],
        10,
    );

    assert_eq!(queue.current_track_id(), None);
    assert_eq!(queue.next_track_id(), None);
    assert_eq!(queue.ordered_track_ids(), &[track_id(1), track_id(3)]);
}

#[test]
fn reordering_the_source_continues_unshuffled_playback_in_the_new_order() {
    let mut queue = queue_with_options(track_id(2), PlaybackOptions::default());
    assert!(queue.enqueue_at_end(&[track_id(9)]));

    queue.reorder_source(&[track_id(3), track_id(2), track_id(1)]);

    assert_eq!(
        queue.ordered_track_ids(),
        &[track_id(3), track_id(2), track_id(1)]
    );
    assert_eq!(
        queue.play_order_track_ids(),
        &[track_id(3), track_id(2), track_id(9), track_id(1)]
    );
    assert_eq!(queue.current_track_id(), Some(track_id(2)));
}

#[test]
fn reordering_the_source_keeps_a_shuffled_play_order() {
    let options = PlaybackOptions {
        shuffle_mode: ShuffleMode::Pure,
        ..PlaybackOptions::default()
    };
    let mut queue = queue_with_options(track_id(2), options);
    let rolled = queue.play_order_track_ids();

    queue.reorder_source(&[track_id(3), track_id(2), track_id(1)]);
    assert_eq!(queue.play_order_track_ids(), rolled);

    queue.set_shuffle_mode(ShuffleMode::Off, 10);
    assert_eq!(
        queue.play_order_track_ids(),
        &[track_id(3), track_id(2), track_id(1)]
    );
}

#[test]
fn reordering_the_source_keeps_the_place_of_tracks_the_list_no_longer_shows() {
    let mut queue = PlaybackQueue::new(
        PlaybackQueueSource::Library,
        vec![track_id(1), track_id(2), track_id(3), track_id(4)],
        track_id(1),
        PlaybackOptions::default(),
        10,
    );

    // Track 2 left the list; track 9 was never in the source.
    queue.reorder_source(&[track_id(9), track_id(4), track_id(3), track_id(1)]);

    assert_eq!(
        queue.ordered_track_ids(),
        &[track_id(4), track_id(2), track_id(3), track_id(1)]
    );
}

#[test]
fn a_track_listed_twice_is_queued_once_at_its_first_place() {
    // History lists a replayed song once per play.
    let mut queue = PlaybackQueue::new(
        PlaybackQueueSource::History,
        vec![track_id(1), track_id(2), track_id(1), track_id(3)],
        track_id(1),
        PlaybackOptions::default(),
        10,
    );

    let mut played = vec![track_id(1)];
    while let Some(next) = queue.next_track_id() {
        assert!(played.len() < 4, "playback loops: {played:?}");
        queue.move_to_track(next);
        played.push(next);
    }

    assert_eq!(played, [track_id(1), track_id(2), track_id(3)]);
    queue.reorder_source(&[track_id(3), track_id(1), track_id(3), track_id(2)]);
    assert_eq!(
        queue.ordered_track_ids(),
        &[track_id(3), track_id(1), track_id(2)]
    );
}

#[test]
fn appending_to_the_source_keeps_everything_already_queued() {
    let mut queue = queue_with_options(track_id(2), PlaybackOptions::default());
    assert!(queue.enqueue_at_end(&[track_id(9)]));

    queue.append_to_source(&[track_id(4), track_id(5)]);

    assert_eq!(
        queue.play_order_track_ids(),
        &[
            track_id(1),
            track_id(2),
            track_id(9),
            track_id(3),
            track_id(4),
            track_id(5)
        ]
    );
    assert_eq!(queue.current_track_id(), Some(track_id(2)));
}

#[test]
fn appending_to_the_source_does_not_queue_a_curated_track_twice() {
    let mut queue = queue_with_options(track_id(2), PlaybackOptions::default());
    assert!(queue.enqueue_at_end(&[track_id(9)]));

    queue.append_to_source(&[track_id(9)]);

    assert_eq!(
        queue.play_order_track_ids(),
        &[track_id(1), track_id(2), track_id(9), track_id(3)]
    );
}

#[test]
fn track_ids_cover_the_source_and_curated_entries() {
    let mut queue = queue_with_options(track_id(2), PlaybackOptions::default());
    assert!(queue.enqueue_at_end(&[track_id(9)]));

    let track_ids: HashSet<PlayableId> = queue.track_ids().collect();

    assert_eq!(
        track_ids,
        HashSet::from([track_id(1), track_id(2), track_id(3), track_id(9)])
    );
}

#[test]
fn replacing_source_preserves_playable_curated_tracks_outside_the_source() {
    let mut queue = PlaybackQueue::new(
        PlaybackQueueSource::Album,
        vec![track_id(1), track_id(2)],
        track_id(1),
        PlaybackOptions::default(),
        10,
    );
    assert!(queue.enqueue_at_end(&[track_id(9)]));

    queue.replace_source(
        PlaybackQueueSource::Album,
        vec![track_id(1), track_id(2)],
        &[track_id(1), track_id(2), track_id(9)],
        10,
    );

    assert_eq!(
        queue.play_order_track_ids(),
        &[track_id(1), track_id(9), track_id(2)]
    );
}

#[test]
fn replacing_source_drops_curated_tracks_that_are_no_longer_playable() {
    let mut queue = PlaybackQueue::new(
        PlaybackQueueSource::Album,
        vec![track_id(1), track_id(2)],
        track_id(1),
        PlaybackOptions::default(),
        10,
    );
    assert!(queue.enqueue_at_end(&[track_id(9)]));

    queue.replace_source(
        PlaybackQueueSource::Album,
        vec![track_id(1), track_id(2)],
        &[track_id(1), track_id(2)],
        10,
    );

    assert_eq!(queue.play_order_track_ids(), &[track_id(1), track_id(2)]);
}

#[test]
fn enqueue_after_current_inserts_at_current_plus_one() {
    let mut queue = queue_with_options(track_id(2), PlaybackOptions::default());

    assert!(queue.enqueue_after_current(&[track_id(9)]));

    assert_eq!(
        queue.ordered_track_ids(),
        &[track_id(1), track_id(2), track_id(3)]
    );
    assert_eq!(
        queue.play_order_track_ids(),
        &[track_id(1), track_id(2), track_id(9), track_id(3)]
    );
    assert_eq!(queue.next_track_id(), Some(track_id(9)));
}

#[test]
fn enqueue_after_current_moves_track_already_later_in_queue() {
    let mut queue = queue_with_options(track_id(1), PlaybackOptions::default());

    assert!(queue.enqueue_after_current(&[track_id(3)]));

    assert_eq!(
        queue.ordered_track_ids(),
        &[track_id(1), track_id(2), track_id(3)]
    );
    assert_eq!(
        queue.play_order_track_ids(),
        &[track_id(1), track_id(3), track_id(2)]
    );
    assert_eq!(queue.next_track_id(), Some(track_id(3)));
}

#[test]
fn enqueue_after_current_inserts_multiple_in_order() {
    let mut queue = queue_with_options(track_id(1), PlaybackOptions::default());

    assert!(queue.enqueue_after_current(&[track_id(9), track_id(8)]));

    assert_eq!(
        queue.play_order_track_ids(),
        &[
            track_id(1),
            track_id(9),
            track_id(8),
            track_id(2),
            track_id(3),
        ]
    );
}

#[test]
fn enqueue_after_current_dedupes_repeated_candidates() {
    let mut queue = queue_with_options(track_id(1), PlaybackOptions::default());

    assert!(queue.enqueue_after_current(&[track_id(9), track_id(9), track_id(8)]));

    assert_eq!(
        queue.play_order_track_ids(),
        &[
            track_id(1),
            track_id(9),
            track_id(8),
            track_id(2),
            track_id(3)
        ]
    );
}

#[test]
fn enqueue_after_current_skips_currently_playing_track() {
    let mut queue = queue_with_options(track_id(2), PlaybackOptions::default());

    assert!(!queue.enqueue_after_current(&[track_id(2)]));
    assert_eq!(
        queue.ordered_track_ids(),
        &[track_id(1), track_id(2), track_id(3)]
    );
}

#[test]
fn enqueue_after_current_returns_false_with_no_current_track() {
    let mut queue = PlaybackQueue::empty(PlaybackOptions::default());

    assert!(!queue.enqueue_after_current(&[track_id(1)]));
    assert!(queue.ordered_track_ids().is_empty());
}

#[test]
fn enqueue_at_end_appends_to_curated_region_before_continuation() {
    let mut queue = queue_with_options(track_id(2), PlaybackOptions::default());

    assert!(queue.enqueue_at_end(&[track_id(9)]));

    assert_eq!(
        queue.ordered_track_ids(),
        &[track_id(1), track_id(2), track_id(3)]
    );
    assert_eq!(
        queue.play_order_track_ids(),
        &[track_id(1), track_id(2), track_id(9), track_id(3)]
    );
    assert_eq!(queue.next_track_id(), Some(track_id(9)));
}

#[test]
fn enqueue_at_end_moves_source_track_into_curated_region() {
    let mut queue = queue_with_options(track_id(1), PlaybackOptions::default());

    assert!(queue.enqueue_at_end(&[track_id(2)]));

    assert_eq!(
        queue.ordered_track_ids(),
        &[track_id(1), track_id(2), track_id(3)]
    );
    assert_eq!(
        queue.play_order_track_ids(),
        &[track_id(1), track_id(2), track_id(3)]
    );
    assert_eq!(queue.next_track_id(), Some(track_id(2)));
}

#[test]
fn enqueue_at_end_appends_multiple_in_order() {
    let mut queue = queue_with_options(track_id(1), PlaybackOptions::default());

    assert!(queue.enqueue_at_end(&[track_id(9), track_id(8)]));

    assert_eq!(
        queue.play_order_track_ids(),
        &[
            track_id(1),
            track_id(9),
            track_id(8),
            track_id(2),
            track_id(3),
        ]
    );
}

#[test]
fn enqueue_at_end_dedupes_repeated_candidates() {
    let mut queue = queue_with_options(track_id(1), PlaybackOptions::default());

    assert!(queue.enqueue_at_end(&[track_id(9), track_id(9), track_id(8)]));

    assert_eq!(
        queue.play_order_track_ids(),
        &[
            track_id(1),
            track_id(9),
            track_id(8),
            track_id(2),
            track_id(3),
        ]
    );
}

#[test]
fn enqueue_at_end_skips_currently_playing_track() {
    let mut queue = queue_with_options(track_id(2), PlaybackOptions::default());

    assert!(!queue.enqueue_at_end(&[track_id(2)]));
    assert_eq!(
        queue.ordered_track_ids(),
        &[track_id(1), track_id(2), track_id(3)]
    );
}

#[test]
fn enqueue_at_end_returns_false_with_no_current_track() {
    let mut queue = PlaybackQueue::empty(PlaybackOptions::default());

    assert!(!queue.enqueue_at_end(&[track_id(1)]));
    assert!(queue.ordered_track_ids().is_empty());
}

#[test]
fn enqueue_at_end_follows_existing_curated_entries_not_source_continuation() {
    let mut queue = PlaybackQueue::new(
        PlaybackQueueSource::Library,
        vec![track_id(1), track_id(2), track_id(3), track_id(4)],
        track_id(1),
        PlaybackOptions::default(),
        10,
    );

    assert!(queue.enqueue_after_current(&[track_id(4)]));
    assert!(queue.enqueue_at_end(&[track_id(9)]));

    assert_eq!(
        queue.play_order_track_ids(),
        &[
            track_id(1),
            track_id(4),
            track_id(9),
            track_id(2),
            track_id(3)
        ]
    );
}

#[test]
fn enqueue_after_current_precedes_existing_curated_entries() {
    let mut queue = queue_with_options(track_id(1), PlaybackOptions::default());

    assert!(queue.enqueue_at_end(&[track_id(9)]));
    assert!(queue.enqueue_after_current(&[track_id(8)]));

    assert_eq!(
        queue.play_order_track_ids(),
        &[
            track_id(1),
            track_id(8),
            track_id(9),
            track_id(2),
            track_id(3)
        ]
    );
}

#[test]
fn enqueue_at_end_precedes_pure_shuffle_continuation_too() {
    let mut queue = queue_with_options(
        track_id(2),
        PlaybackOptions {
            shuffle_mode: ShuffleMode::Pure,
            repeat_mode: RepeatMode::Off,
        },
    );

    assert!(queue.enqueue_at_end(&[track_id(9)]));

    let play_order = queue.play_order_track_ids();
    assert_eq!(play_order.first().copied(), Some(track_id(2)));
    assert_eq!(play_order.get(1).copied(), Some(track_id(9)));
    assert_eq!(queue.next_track_id(), Some(track_id(9)));
}

#[test]
fn enqueue_after_current_inserts_in_pure_shuffle_play_order_too() {
    let mut queue = queue_with_options(
        track_id(2),
        PlaybackOptions {
            shuffle_mode: ShuffleMode::Pure,
            repeat_mode: RepeatMode::Off,
        },
    );

    assert!(queue.enqueue_after_current(&[track_id(9)]));

    let play_order = queue.play_order_track_ids();
    assert_eq!(play_order.first().copied(), Some(track_id(2)));
    assert_eq!(play_order.get(1).copied(), Some(track_id(9)));
    assert_eq!(queue.next_track_id(), Some(track_id(9)));
}

#[test]
fn shuffle_rebuild_preserves_curated_up_next_before_continuation() {
    let mut queue = queue_with_options(track_id(2), PlaybackOptions::default());
    assert!(queue.enqueue_at_end(&[track_id(9)]));

    queue.cycle_shuffle_mode(10);

    assert_eq!(queue.options().shuffle_mode, ShuffleMode::Pure);
    assert_eq!(queue.next_track_id(), Some(track_id(9)));
    assert_eq!(queue.play_order_track_ids().get(1), Some(&track_id(9)));
}

#[test]
fn lazy_queue_starts_with_current_track_in_history() {
    let queue = queue_with_options(
        track_id(2),
        PlaybackOptions {
            shuffle_mode: ShuffleMode::Smart,
            repeat_mode: RepeatMode::Off,
        },
    );

    assert_eq!(queue.current_track_id(), Some(track_id(2)));
    assert_eq!(queue.play_order_track_ids(), &[track_id(2)]);
    assert_eq!(queue.next_track_id(), None);
    assert!(queue.needs_lazy_pick());
}

#[test]
fn lazy_queue_appends_pick_and_walks_history_back_and_forth() {
    let mut queue = queue_with_options(
        track_id(1),
        PlaybackOptions {
            shuffle_mode: ShuffleMode::Smart,
            repeat_mode: RepeatMode::Off,
        },
    );
    assert!(queue.lazy_append_pick(track_id(3)));
    assert_eq!(queue.next_track_id(), Some(track_id(3)));

    // Advance: cursor moves onto the appended pick.
    assert!(queue.move_to_track(track_id(3)));
    assert_eq!(queue.current_track_id(), Some(track_id(3)));
    assert_eq!(queue.previous_track_id(), Some(track_id(1)));
    assert_eq!(queue.next_track_id(), None);
    assert!(queue.needs_lazy_pick());

    // Step back: cursor moves onto seed, next now revisits the
    // already-picked track 3 (no fresh pick).
    assert!(queue.move_to_track(track_id(1)));
    assert!(!queue.needs_lazy_pick());
    assert_eq!(queue.next_track_id(), Some(track_id(3)));
}

#[test]
fn lazy_queue_move_to_track_outside_history_resets_branch() {
    // move_to_track is the auto-advance hook; in normal flow the
    // target is always already in history (the picker put it
    // there). The defensive branch — target not in history —
    // truncates speculative picks past the current cursor and
    // pushes the new track as the head of a fresh sub-sequence.
    let mut queue = queue_with_options(
        track_id(1),
        PlaybackOptions {
            shuffle_mode: ShuffleMode::Smart,
            repeat_mode: RepeatMode::Off,
        },
    );
    assert!(queue.lazy_append_pick(track_id(3)));
    assert!(queue.move_to_track(track_id(3)));
    // History is now [1, 3] with cursor at 1. Step back to track 1.
    assert!(queue.move_to_track(track_id(1)));
    assert_eq!(queue.current_track_id(), Some(track_id(1)));
    // From cursor=0 jump to a track that is not in history. That
    // truncates the speculative tail and pushes the new track.
    assert!(queue.move_to_track(track_id(2)));
    assert_eq!(queue.play_order_track_ids(), &[track_id(1), track_id(2)]);
    assert_eq!(queue.current_track_id(), Some(track_id(2)));
    assert_eq!(queue.next_track_id(), None);
}

#[test]
fn lazy_queue_move_to_track_within_history_walks_cursor() {
    // The everyday Previous → Next pattern. After picking a few
    // tracks the user steps back to a mid-history entry; the
    // cursor walks rather than truncating, so a subsequent Next
    // replays the already-chosen successor.
    let mut queue = queue_with_options(
        track_id(1),
        PlaybackOptions {
            shuffle_mode: ShuffleMode::Smart,
            repeat_mode: RepeatMode::Off,
        },
    );
    assert!(queue.lazy_append_pick(track_id(3)));
    assert!(queue.move_to_track(track_id(3)));
    assert!(queue.lazy_append_pick(track_id(2)));
    assert!(queue.move_to_track(track_id(2)));
    // history = [1, 3, 2], cursor = 2. Step back to track 3.
    assert!(queue.move_to_track(track_id(3)));
    assert_eq!(queue.current_track_id(), Some(track_id(3)));
    // Next now replays the already-picked track 2 instead of
    // consulting the picker.
    assert!(!queue.needs_lazy_pick());
    assert_eq!(queue.next_track_id(), Some(track_id(2)));
    assert_eq!(
        queue.play_order_track_ids(),
        &[track_id(1), track_id(3), track_id(2)]
    );
}

#[test]
fn lazy_queue_replaying_the_current_entry_keeps_its_place_in_history() {
    // Repeat One replays the current track through `move_to_track`. When
    // that track also appears later in the history, the replay must stay
    // on the entry being played rather than jump to the later copy, which
    // would drop everything picked in between from Up Next.
    let mut queue = queue_with_options(
        track_id(1),
        PlaybackOptions {
            shuffle_mode: ShuffleMode::Smart,
            repeat_mode: RepeatMode::One,
        },
    );
    for pick in [2, 3, 1] {
        assert!(queue.lazy_append_pick(track_id(pick)));
        assert!(queue.move_to_track(track_id(pick)));
    }
    // history = [1, 2, 3, 1]; step back to its first entry.
    for previous in [3, 2, 1] {
        assert!(queue.move_to_track(track_id(previous)));
    }
    assert_eq!(queue.next_track_id(), Some(track_id(2)));

    assert!(queue.move_to_track(track_id(1)));
    assert_eq!(queue.current_track_id(), Some(track_id(1)));
    assert_eq!(queue.next_track_id(), Some(track_id(2)));
    assert_eq!(
        queue.play_order_track_ids(),
        &[track_id(1), track_id(2), track_id(3), track_id(1)]
    );
}

#[test]
fn smart_shuffle_downgrades_to_pure_for_ad_hoc_sources() {
    // Album / SmartPlaylist / SearchResults are explicit listening
    // contexts; Smart's discovery-oriented signals would be
    // inappropriate there. The user's setting is preserved (the
    // `shuffle_mode` option stays `Smart`), but the layout is
    // built as if Pure was requested.
    for source in [
        PlaybackQueueSource::Album,
        PlaybackQueueSource::SmartPlaylist(SmartPlaylistId::new(1).expect("valid id")),
        PlaybackQueueSource::SearchResults {
            within: Box::new(PlaybackQueueSource::Library),
            query: "abba".to_owned(),
        },
    ] {
        assert_eq!(
            effective_shuffle_mode(ShuffleMode::Smart, &source),
            ShuffleMode::Pure
        );
    }
    // Library and Playlist contexts still honour Smart.
    assert_eq!(
        effective_shuffle_mode(ShuffleMode::Smart, &PlaybackQueueSource::Library),
        ShuffleMode::Smart
    );
}

#[test]
fn only_effective_smart_shuffle_uses_lazy_continuation() {
    let smart_options = PlaybackOptions {
        shuffle_mode: ShuffleMode::Smart,
        repeat_mode: RepeatMode::Off,
    };

    assert!(queue_with_options(track_id(1), smart_options).uses_lazy_continuation());
    assert!(
        !PlaybackQueue::new(
            PlaybackQueueSource::Album,
            vec![track_id(1), track_id(2), track_id(3)],
            track_id(1),
            smart_options,
            10,
        )
        .uses_lazy_continuation()
    );
    assert!(!queue_with_options(track_id(1), PlaybackOptions::default()).uses_lazy_continuation());
}

#[test]
fn lazy_enqueue_after_current_inserts_between_cursor_and_picked_next() {
    let mut queue = queue_with_options(
        track_id(1),
        PlaybackOptions {
            shuffle_mode: ShuffleMode::Smart,
            repeat_mode: RepeatMode::Off,
        },
    );
    assert!(queue.lazy_append_pick(track_id(3)));

    // Enqueue Next track 2: should sit before the picked successor.
    assert!(queue.enqueue_after_current(&[track_id(2)]));
    assert_eq!(
        queue.play_order_track_ids(),
        &[track_id(1), track_id(2), track_id(3)]
    );
    assert_eq!(queue.next_track_id(), Some(track_id(2)));
}

#[test]
fn lazy_enqueue_at_end_drains_before_picker_is_consulted() {
    let mut queue = queue_with_options(
        track_id(1),
        PlaybackOptions {
            shuffle_mode: ShuffleMode::Smart,
            repeat_mode: RepeatMode::Off,
        },
    );

    assert!(queue.enqueue_at_end(&[track_id(9)]));
    assert_eq!(queue.next_track_id(), Some(track_id(9)));
    assert!(!queue.needs_lazy_pick());

    assert!(queue.move_to_track(track_id(9)));
    assert!(queue.needs_lazy_pick());
}

#[test]
fn upcoming_track_ids_returns_play_order_after_current() {
    let queue = queue_with_options(track_id(2), PlaybackOptions::default());

    assert_eq!(queue.upcoming_track_ids(), &[track_id(3)]);
}

#[test]
fn upcoming_track_ids_is_empty_at_the_tail() {
    let queue = queue_with_options(track_id(3), PlaybackOptions::default());

    assert!(queue.upcoming_track_ids().is_empty());
}

#[test]
fn upcoming_track_ids_does_not_wrap_under_repeat_all() {
    // Repeat-all wrapping is a navigation behaviour, not queue content:
    // the upcoming list is still the positional tail after the current
    // track, even though `next_track_id` wraps to the head.
    let queue = queue_with_options(
        track_id(3),
        PlaybackOptions {
            shuffle_mode: ShuffleMode::Off,
            repeat_mode: RepeatMode::All,
        },
    );

    assert!(queue.upcoming_track_ids().is_empty());
    assert_eq!(queue.next_track_id(), Some(track_id(1)));
}

#[test]
fn upcoming_track_ids_follows_pure_shuffle_order() {
    let queue = queue_with_options(
        track_id(3),
        PlaybackOptions {
            shuffle_mode: ShuffleMode::Pure,
            repeat_mode: RepeatMode::Off,
        },
    );

    assert_eq!(
        queue.upcoming_track_ids(),
        &queue.play_order_track_ids()[1..]
    );
}

#[test]
fn contains_upcoming_track_excludes_current_and_played_entries() {
    let queue = queue_with_options(track_id(2), PlaybackOptions::default());

    assert!(!queue.contains_upcoming_track(track_id(1)));
    assert!(!queue.contains_upcoming_track(track_id(2)));
    assert!(queue.contains_upcoming_track(track_id(3)));
}

#[test]
fn upcoming_preview_includes_all_curated_entries_and_caps_continuation() {
    let mut queue = PlaybackQueue::new(
        PlaybackQueueSource::Library,
        (1..=20).map(track_id).collect(),
        track_id(1),
        PlaybackOptions::default(),
        10,
    );
    assert!(queue.enqueue_at_end(&[track_id(19), track_id(20), track_id(99)]));

    let preview = queue.upcoming_preview(3);
    assert_eq!(
        preview
            .iter()
            .map(|entry| entry.track_id())
            .collect::<Vec<_>>(),
        &[
            track_id(19),
            track_id(20),
            track_id(99),
            track_id(2),
            track_id(3),
            track_id(4),
        ]
    );
    assert_eq!(
        preview.iter().map(|entry| entry.kind()).collect::<Vec<_>>(),
        &[
            PlaybackQueueEntryKind::Curated,
            PlaybackQueueEntryKind::Curated,
            PlaybackQueueEntryKind::Curated,
            PlaybackQueueEntryKind::Continuation,
            PlaybackQueueEntryKind::Continuation,
            PlaybackQueueEntryKind::Continuation,
        ]
    );
}

#[test]
fn remove_tracks_drops_every_given_track_from_the_queue() {
    let mut queue = queue_with_options(track_id(2), PlaybackOptions::default());

    queue.remove_tracks(&HashSet::from([track_id(1), track_id(2)]));

    assert_eq!(queue.ordered_track_ids(), &[track_id(3)]);
    assert_eq!(queue.play_order_track_ids(), &[track_id(3)]);
    assert_eq!(queue.current_track_id(), None);
}

#[test]
fn remove_tracks_keeps_the_lazy_cursor_on_the_current_track() {
    let mut queue = queue_with_options(
        track_id(1),
        PlaybackOptions {
            shuffle_mode: ShuffleMode::Smart,
            repeat_mode: RepeatMode::Off,
        },
    );
    assert!(queue.lazy_append_pick(track_id(3)));
    assert!(queue.move_to_track(track_id(3)));

    queue.remove_tracks(&HashSet::from([track_id(1)]));

    assert_eq!(queue.play_order_track_ids(), &[track_id(3)]);
    assert_eq!(queue.current_track_id(), Some(track_id(3)));
    assert_eq!(queue.previous_track_id(), None);
}

#[test]
fn remove_from_queue_excises_upcoming_track_without_reshuffle() {
    let mut queue = queue_with_options(track_id(1), PlaybackOptions::default());
    assert!(queue.enqueue_after_current(&[track_id(3)]));

    assert!(queue.remove_from_queue(track_id(3)));

    assert_eq!(
        queue.ordered_track_ids(),
        &[track_id(1), track_id(2), track_id(3)]
    );
    assert_eq!(queue.play_order_track_ids(), &[track_id(1), track_id(2)]);
    assert_eq!(queue.upcoming_track_ids(), &[track_id(2)]);
}

#[test]
fn remove_from_queue_refuses_current_track() {
    let mut queue = queue_with_options(track_id(2), PlaybackOptions::default());

    assert!(!queue.remove_from_queue(track_id(2)));
    assert_eq!(
        queue.ordered_track_ids(),
        &[track_id(1), track_id(2), track_id(3)]
    );
}

#[test]
fn remove_from_queue_refuses_already_played_track() {
    // Track 1 sits before the current track (already played); it is not
    // part of the upcoming queue, so the per-track evict leaves it alone.
    let mut queue = queue_with_options(track_id(2), PlaybackOptions::default());

    assert!(!queue.remove_from_queue(track_id(1)));
    assert_eq!(
        queue.ordered_track_ids(),
        &[track_id(1), track_id(2), track_id(3)]
    );
}

/// A continuation track taken out is skipped in this play order only:
/// the source keeps it, so laying the order out again brings it back.
#[test]
fn remove_from_queue_skips_a_continuation_track_in_this_play_order_only() {
    let mut queue = queue_with_options(track_id(1), PlaybackOptions::default());

    assert!(queue.remove_from_queue(track_id(2)));

    assert_eq!(queue.play_order_track_ids(), &[track_id(1), track_id(3)]);
    assert_eq!(queue.next_track_id(), Some(track_id(3)));
    assert_eq!(
        queue.ordered_track_ids(),
        &[track_id(1), track_id(2), track_id(3)]
    );

    queue.set_shuffle_mode(ShuffleMode::Pure, 7);
    queue.set_shuffle_mode(ShuffleMode::Off, 7);
    assert_eq!(
        queue.play_order_track_ids(),
        &[track_id(1), track_id(2), track_id(3)]
    );
}

/// Smart Shuffle may pick a track it already played. Removing the
/// upcoming occurrence leaves the played one, so Previous still steps
/// back to it.
#[test]
fn remove_from_queue_keeps_a_played_occurrence_of_the_track() {
    let mut queue = PlaybackQueue::new(
        PlaybackQueueSource::Library,
        vec![track_id(1), track_id(2)],
        track_id(1),
        PlaybackOptions {
            shuffle_mode: ShuffleMode::Smart,
            repeat_mode: RepeatMode::Off,
        },
        10,
    );
    assert!(queue.lazy_append_pick(track_id(2)));
    assert!(queue.move_to_track(track_id(2)));
    assert!(queue.lazy_append_pick(track_id(1)));
    assert_eq!(queue.upcoming_track_ids(), &[track_id(1)]);

    assert!(queue.remove_from_queue(track_id(1)));

    assert!(queue.upcoming_track_ids().is_empty());
    assert_eq!(queue.current_track_id(), Some(track_id(2)));
    assert_eq!(queue.previous_track_id(), Some(track_id(1)));
}

/// The last upcoming track can go too: playback then ends with the
/// current track.
#[test]
fn remove_from_queue_takes_the_last_upcoming_track() {
    let mut queue = queue_with_options(track_id(2), PlaybackOptions::default());

    assert!(queue.remove_from_queue(track_id(3)));

    assert!(queue.upcoming_track_ids().is_empty());
    assert_eq!(queue.next_track_id(), None);
    assert_eq!(queue.previous_track_id(), Some(track_id(1)));
}

/// Clearing takes out the tracks queued from outside the list being
/// played, and nothing else.
#[test]
fn clear_curated_removes_the_tracks_queued_from_outside_the_source() {
    let mut queue = queue_with_options(track_id(1), PlaybackOptions::default());
    assert!(queue.enqueue_after_current(&[track_id(8), track_id(9)]));
    assert_eq!(
        queue.upcoming_track_ids(),
        &[track_id(8), track_id(9), track_id(2), track_id(3)]
    );

    assert!(queue.clear_curated());

    assert_eq!(queue.current_track_id(), Some(track_id(1)));
    assert_eq!(queue.upcoming_track_ids(), &[track_id(2), track_id(3)]);
    assert!(!queue.clear_curated(), "nothing is left to clear");
}

/// A drag makes the moved track and those it passes part of Up Next.
/// They belong to the list being played: clearing returns them to their
/// places in it rather than dropping them.
#[test]
fn clear_curated_returns_the_source_s_tracks_to_their_places() {
    let mut queue = PlaybackQueue::new(
        PlaybackQueueSource::Library,
        vec![track_id(1), track_id(2), track_id(3), track_id(4)],
        track_id(2),
        PlaybackOptions::default(),
        10,
    );
    assert!(queue.enqueue_after_current(&[track_id(1)]));
    assert!(queue.move_within_queue(track_id(4), track_id(3), false));
    assert_eq!(
        queue.upcoming_track_ids(),
        &[track_id(1), track_id(4), track_id(3)]
    );

    assert!(queue.clear_curated());

    assert_eq!(queue.upcoming_track_ids(), &[track_id(3), track_id(4)]);
    assert_eq!(queue.previous_track_id(), Some(track_id(1)));
    assert!(
        queue
            .upcoming_preview(10)
            .iter()
            .all(|entry| !entry.is_curated())
    );
}

/// A shuffled order has no places to return tracks to: the source's
/// tracks stay where they are, no longer queued, and the rolled order
/// behind them is untouched.
#[test]
fn clear_curated_keeps_a_shuffled_order_as_rolled() {
    let mut queue = PlaybackQueue::new(
        PlaybackQueueSource::Library,
        vec![track_id(1), track_id(2), track_id(3), track_id(4)],
        track_id(1),
        PlaybackOptions {
            shuffle_mode: ShuffleMode::Pure,
            repeat_mode: RepeatMode::Off,
        },
        10,
    );
    let rolled = queue.upcoming_track_ids();
    assert!(queue.move_within_queue(rolled[2], rolled[0], false));
    assert!(queue.enqueue_after_current(&[track_id(9)]));
    let moved: Vec<PlayableId> = vec![rolled[2], rolled[0], rolled[1]];

    assert!(queue.clear_curated());

    assert_eq!(queue.upcoming_track_ids(), moved);
    assert!(
        queue
            .upcoming_preview(10)
            .iter()
            .all(|entry| !entry.is_curated())
    );
}

/// Under Smart Shuffle the queued tracks leave and the played history
/// stays, so Previous still steps back.
#[test]
fn clear_curated_keeps_the_smart_shuffle_history() {
    let mut queue = queue_with_options(
        track_id(1),
        PlaybackOptions {
            shuffle_mode: ShuffleMode::Smart,
            repeat_mode: RepeatMode::Off,
        },
    );
    assert!(queue.lazy_append_pick(track_id(2)));
    assert!(queue.move_to_track(track_id(2)));
    assert!(queue.enqueue_at_end(&[track_id(3)]));

    assert!(queue.clear_curated());

    assert!(queue.upcoming_track_ids().is_empty());
    assert_eq!(queue.current_track_id(), Some(track_id(2)));
    assert_eq!(queue.previous_track_id(), Some(track_id(1)));
}

/// The entries behind the current track are listed nearest first, and
/// each is stepped back to by how far behind it lies.
#[test]
fn the_entries_behind_the_current_track_are_stepped_back_to() {
    let mut queue = queue_with_options(track_id(3), PlaybackOptions::default());

    assert_eq!(queue.previous_preview(10), [track_id(2), track_id(1)]);
    assert_eq!(queue.previous_preview(1), [track_id(2)]);
    assert_eq!(queue.track_behind(0), None);
    assert_eq!(queue.track_behind(2), Some(track_id(1)));
    assert_eq!(queue.track_behind(3), None);
    assert!(!queue.move_back(3));
    assert_eq!(queue.current_track_id(), Some(track_id(3)));

    assert!(queue.move_back(2));

    assert_eq!(queue.current_track_id(), Some(track_id(1)));
    assert!(queue.previous_preview(10).is_empty());
    assert_eq!(queue.upcoming_track_ids(), [track_id(2), track_id(3)]);
}

/// A Smart Shuffle history can hold a track twice: stepping back goes to
/// the occurrence picked, and the history ahead of it stays.
#[test]
fn stepping_back_reaches_each_occurrence_of_a_track_played_twice() {
    let mut queue = queue_with_options(
        track_id(1),
        PlaybackOptions {
            shuffle_mode: ShuffleMode::Smart,
            repeat_mode: RepeatMode::Off,
        },
    );
    for pick in [2, 1, 3] {
        assert!(queue.lazy_append_pick(track_id(pick)));
        assert!(queue.move_to_track(track_id(pick)));
    }
    assert_eq!(
        queue.previous_preview(10),
        [track_id(1), track_id(2), track_id(1)]
    );

    assert!(queue.move_back(3));

    assert_eq!(queue.current_track_id(), Some(track_id(1)));
    assert!(queue.previous_preview(10).is_empty());
    assert_eq!(queue.next_track_id(), Some(track_id(2)));
    assert!(queue.move_to_track(track_id(2)));
    assert_eq!(queue.next_track_id(), Some(track_id(1)));
}

#[test]
fn remove_from_queue_keeps_pure_shuffle_order_intact() {
    let mut queue = queue_with_options(
        track_id(2),
        PlaybackOptions {
            shuffle_mode: ShuffleMode::Pure,
            repeat_mode: RepeatMode::Off,
        },
    );
    let evicted = queue.upcoming_track_ids()[0];
    assert!(queue.enqueue_after_current(&[evicted]));
    let expected: Vec<PlayableId> = queue
        .play_order_track_ids()
        .iter()
        .copied()
        .filter(|id| *id != evicted)
        .collect();

    assert!(queue.remove_from_queue(evicted));

    assert_eq!(queue.play_order_track_ids(), expected.as_slice());
    assert!(queue.ordered_track_ids().contains(&evicted));
}

#[test]
fn move_within_queue_places_track_after_target() {
    let mut queue = PlaybackQueue::new(
        PlaybackQueueSource::Library,
        vec![track_id(1), track_id(2), track_id(3), track_id(4)],
        track_id(1),
        PlaybackOptions::default(),
        10,
    );
    assert!(queue.enqueue_after_current(&[track_id(2), track_id(3), track_id(4)]));

    // Upcoming is [2, 3, 4]; move 2 to immediately after 4.
    assert!(queue.move_within_queue(track_id(2), track_id(4), true));

    assert_eq!(
        queue.upcoming_track_ids(),
        &[track_id(3), track_id(4), track_id(2)]
    );
    assert_eq!(queue.next_track_id(), Some(track_id(3)));
}

#[test]
fn move_within_queue_places_track_before_target() {
    let mut queue = PlaybackQueue::new(
        PlaybackQueueSource::Library,
        vec![track_id(1), track_id(2), track_id(3), track_id(4)],
        track_id(1),
        PlaybackOptions::default(),
        10,
    );
    assert!(queue.enqueue_after_current(&[track_id(2), track_id(3), track_id(4)]));

    // Upcoming is [2, 3, 4]; move 4 to immediately before 2.
    assert!(queue.move_within_queue(track_id(4), track_id(2), false));

    assert_eq!(
        queue.upcoming_track_ids(),
        &[track_id(4), track_id(2), track_id(3)]
    );
}

#[test]
fn move_within_queue_leaves_source_pool_membership_unchanged() {
    let mut queue = PlaybackQueue::new(
        PlaybackQueueSource::Library,
        vec![track_id(1), track_id(2), track_id(3), track_id(4)],
        track_id(1),
        PlaybackOptions::default(),
        10,
    );
    assert!(queue.enqueue_after_current(&[track_id(2), track_id(3), track_id(4)]));

    assert!(queue.move_within_queue(track_id(2), track_id(4), true));

    let mut pool = queue.ordered_track_ids().to_vec();
    pool.sort_unstable();
    assert_eq!(
        pool,
        vec![track_id(1), track_id(2), track_id(3), track_id(4)]
    );
}

fn upcoming_kinds(queue: &PlaybackQueue) -> Vec<(PlayableId, bool)> {
    queue
        .upcoming_preview(usize::MAX)
        .into_iter()
        .map(|entry| (entry.track_id(), entry.is_curated()))
        .collect()
}

#[test]
fn a_continuation_track_moved_up_joins_up_next_with_the_tracks_above_it() {
    let tracks: Vec<PlayableId> = (1..=6).map(track_id).collect();
    let mut queue = PlaybackQueue::new(
        PlaybackQueueSource::Library,
        tracks,
        track_id(1),
        PlaybackOptions::default(),
        10,
    );

    // Upcoming is the continuation [2, 3, 4, 5, 6]; move 5 before 3.
    assert!(queue.move_within_queue(track_id(5), track_id(3), false));

    let expected = [(2, true), (5, true), (3, false), (4, false), (6, false)]
        .map(|(id, curated)| (track_id(id), curated));
    assert_eq!(upcoming_kinds(&queue), expected);
    // Up Next survives a rebuild of the continuation, each track once.
    queue.set_shuffle_mode(ShuffleMode::Pure, 11);
    queue.set_shuffle_mode(ShuffleMode::Off, 12);
    assert_eq!(upcoming_kinds(&queue), expected);
}

#[test]
fn an_up_next_track_moved_into_the_continuation_takes_the_tracks_it_passes() {
    let tracks: Vec<PlayableId> = (1..=5).map(track_id).collect();
    let mut queue = PlaybackQueue::new(
        PlaybackQueueSource::Library,
        tracks,
        track_id(1),
        PlaybackOptions::default(),
        10,
    );
    assert!(queue.enqueue_after_current(&[track_id(5)]));

    // Upcoming is [5 | 2, 3, 4]; move 5 after 3.
    assert!(queue.move_within_queue(track_id(5), track_id(3), true));

    assert_eq!(
        upcoming_kinds(&queue),
        [(2, true), (3, true), (5, true), (4, false)].map(|(id, curated)| (track_id(id), curated))
    );
}

#[test]
fn move_within_queue_refuses_current_or_non_upcoming_tracks() {
    let mut queue = queue_with_options(track_id(2), PlaybackOptions::default());

    // Only upcoming tracks move: neither the current track nor one
    // already played.
    assert!(!queue.move_within_queue(track_id(2), track_id(3), true));
    assert!(!queue.move_within_queue(track_id(3), track_id(1), false));
    assert!(!queue.move_within_queue(track_id(3), track_id(3), true));
    assert_eq!(
        queue.play_order_track_ids(),
        &[track_id(1), track_id(2), track_id(3)]
    );
}

const PURE_SHUFFLE: PlaybackOptions = PlaybackOptions {
    shuffle_mode: ShuffleMode::Pure,
    repeat_mode: RepeatMode::Off,
};

/// The library's tracks 1 to 6, playing track 1.
fn six_track_queue(options: PlaybackOptions) -> PlaybackQueue {
    PlaybackQueue::new(
        PlaybackQueueSource::Library,
        (1..=6).map(track_id).collect(),
        track_id(1),
        options,
        10,
    )
}

fn sorted(mut track_ids: Vec<PlayableId>) -> Vec<PlayableId> {
    track_ids.sort_by_key(|track_id| track_id.library_track_id().map(TrackId::get));
    track_ids
}

#[test]
fn a_shuffle_passes_over_the_tracks_it_is_told_to_skip() {
    let mut queue = six_track_queue(PURE_SHUFFLE);

    queue.set_playback_exclusions(
        Default::default(),
        HashSet::from([track_id(3), track_id(5)]),
    );

    assert_eq!(queue.play_order_track_ids().first(), Some(&track_id(1)));
    assert_eq!(
        sorted(queue.play_order_track_ids()),
        [1, 2, 4, 6].map(track_id)
    );
    assert_eq!(queue.ordered_track_ids().len(), 6, "the source keeps them");
}

#[test]
fn clearing_up_next_does_not_hand_a_skipped_track_back_to_the_shuffle() {
    let mut queue = six_track_queue(PURE_SHUFFLE);
    queue.set_playback_exclusions(Default::default(), HashSet::from([track_id(3)]));
    assert!(queue.enqueue_after_current(&[track_id(3), track_id(4)]));
    assert_eq!(queue.upcoming_track_ids()[..2], [track_id(3), track_id(4)]);

    assert!(queue.clear_curated());

    assert_eq!(
        sorted(queue.upcoming_track_ids()),
        [2, 4, 5, 6].map(track_id),
        "track 4 goes back to the shuffle, track 3 does not"
    );
}

#[test]
fn an_unshuffled_queue_plays_the_tracks_a_shuffle_skips_until_it_is_shuffled() {
    let mut queue = six_track_queue(PlaybackOptions::default());
    queue.set_playback_exclusions(
        Default::default(),
        HashSet::from([track_id(3), track_id(5)]),
    );
    assert_eq!(
        queue.play_order_track_ids(),
        (1..=6).map(track_id).collect::<Vec<_>>()
    );

    queue.set_shuffle_mode(ShuffleMode::Pure, 10);
    assert_eq!(
        sorted(queue.play_order_track_ids()),
        [1, 2, 4, 6].map(track_id)
    );

    queue.set_shuffle_mode(ShuffleMode::Off, 10);
    assert_eq!(
        queue.play_order_track_ids(),
        (1..=6).map(track_id).collect::<Vec<_>>()
    );
}

#[test]
fn a_shuffle_still_plays_a_skipped_track_that_is_current_or_queued_by_hand() {
    let mut queue = six_track_queue(PURE_SHUFFLE);
    assert!(queue.enqueue_after_current(&[track_id(3)]));

    queue.set_playback_exclusions(
        Default::default(),
        HashSet::from([track_id(1), track_id(3)]),
    );

    assert_eq!(
        queue.play_order_track_ids()[..2],
        [track_id(1), track_id(3)]
    );
    assert_eq!(
        sorted(queue.play_order_track_ids()),
        (1..=6).map(track_id).collect::<Vec<_>>()
    );
}

#[test]
fn a_rolled_shuffle_keeps_its_order_when_the_skipped_tracks_change() {
    let mut queue = six_track_queue(PURE_SHUFFLE);
    let rolled = queue.play_order_track_ids();

    queue.set_playback_exclusions(Default::default(), HashSet::from([track_id(4)]));
    let without_four: Vec<PlayableId> = rolled
        .iter()
        .copied()
        .filter(|track_id| *track_id != self::track_id(4))
        .collect();
    assert_eq!(queue.play_order_track_ids(), without_four);

    // No longer skipped, track 4 plays after what was rolled.
    queue.set_playback_exclusions(Default::default(), HashSet::new());
    let with_four_last: Vec<PlayableId> = without_four.into_iter().chain([track_id(4)]).collect();
    assert_eq!(queue.play_order_track_ids(), with_four_last);
}

#[test]
fn a_track_joining_a_shuffled_source_is_left_out_when_a_shuffle_skips_it() {
    let mut queue = six_track_queue(PURE_SHUFFLE);
    queue.set_playback_exclusions(Default::default(), HashSet::from([track_id(8)]));

    queue.append_to_source(&[track_id(7), track_id(8)]);

    assert_eq!(queue.play_order_track_ids().last(), Some(&track_id(7)));
    assert!(!queue.play_order_track_ids().contains(&track_id(8)));
}

#[test]
fn smart_shuffle_is_told_which_tracks_not_to_pick() {
    let mut queue = six_track_queue(PlaybackOptions {
        shuffle_mode: ShuffleMode::Smart,
        repeat_mode: RepeatMode::Off,
    });
    let skipped = HashSet::from([track_id(2)]);

    queue.set_playback_exclusions(Default::default(), skipped.clone());

    let context = queue.lazy_pick_context().expect("a lazy queue");
    assert_eq!(context.skipped_when_shuffling, &skipped);
    assert_eq!(context.candidate_pool.len(), 6);
}

fn queue_with_options(current_track_id: PlayableId, options: PlaybackOptions) -> PlaybackQueue {
    PlaybackQueue::new(
        PlaybackQueueSource::Library,
        vec![track_id(1), track_id(2), track_id(3)],
        current_track_id,
        options,
        10,
    )
}

fn track_id(value: i64) -> PlayableId {
    PlayableId::Library(TrackId::new(value).expect("valid test track id"))
}

#[test]
fn unchecked_tracks_stay_explicitly_playable_but_are_skipped_automatically() {
    let mut queue = queue_with_options(track_id(1), PlaybackOptions::default());
    queue.set_playback_exclusions(HashSet::from([track_id(1), track_id(2)]), HashSet::new());
    assert_eq!(queue.current_track_id(), Some(track_id(1)));
    assert_eq!(queue.next_track_id(), Some(track_id(3)));
    queue.set_shuffle_mode(ShuffleMode::Pure, 42);
    assert_eq!(queue.next_track_id(), Some(track_id(3)));
    queue.set_shuffle_mode(ShuffleMode::Off, 42);
    queue.set_playback_exclusions(HashSet::from([track_id(2), track_id(3)]), HashSet::new());
    assert_eq!(queue.next_track_id(), None);
    queue.set_playback_exclusions(HashSet::new(), HashSet::new());
    assert_eq!(queue.next_track_id(), Some(track_id(2)));
}
