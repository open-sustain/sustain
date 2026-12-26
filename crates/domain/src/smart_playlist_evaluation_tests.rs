// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

use std::num::NonZeroU32;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use crate::{
    Calendar, CalendarDate, Clock, FixedOffsetCalendar, PlayStatistics, Rating,
    SmartPlaylistBoolField, SmartPlaylistBoolRule, SmartPlaylistDateField, SmartPlaylistLimit,
    SmartPlaylistLimitSelection, SmartPlaylistMatchKind, SmartPlaylistNumberField,
    SmartPlaylistNumberOperator, SmartPlaylistRule, SmartPlaylistRuleSet, SmartPlaylistTextField,
    SmartPlaylistTextOperator, Track, TrackId, TrackLocation, TrackMetadata, TrackRelativePath,
};

use super::{SmartPlaylistMatcher, matching_tracks, track_matches_rule};

fn unix(seconds: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
}

/// A clock stopped at an instant, reading its days in UTC.
struct UtcClock(SystemTime);

impl Clock for UtcClock {
    fn now(&self) -> SystemTime {
        self.0
    }

    fn calendar(&self) -> Arc<dyn Calendar> {
        Arc::new(FixedOffsetCalendar::UTC)
    }
}

/// A clock stopped at an instant, reading its days in a fixed zone
/// `offset_hours` ahead of UTC.
struct ZonedClock {
    now: SystemTime,
    offset_hours: i32,
}

impl Clock for ZonedClock {
    fn now(&self) -> SystemTime {
        self.now
    }

    fn calendar(&self) -> Arc<dyn Calendar> {
        Arc::new(FixedOffsetCalendar::new(self.offset_hours * 3_600))
    }
}

fn relative(path: &str) -> TrackRelativePath {
    TrackRelativePath::new(path).expect("relative path is valid")
}

fn track(id: i64, genre: Option<&str>, play_count: u64, year: Option<i32>) -> Track {
    Track {
        id: TrackId::new(id).expect("positive id"),
        location: TrackLocation::available(relative(&format!("track-{id}.flac"))),
        metadata: TrackMetadata {
            title: Some(format!("Title {id}")),
            artist: Some("Artist".to_owned()),
            album: Some("Album".to_owned()),
            genre: genre.map(str::to_owned),
            year,
            duration: Some(Duration::from_secs(200)),
            bitrate_kbps: Some(320),
            ..TrackMetadata::default()
        },
        rating: Rating::unrated(),
        checked: true,
        statistics: PlayStatistics {
            play_count,
            skip_count: 0,
            last_played_at: None,
            last_skipped_at: None,
            date_added_at: Some(unix(1_000)),
        },
        file_size_bytes: None,
        has_embedded_artwork: None,
        file_modified_at: None,
    }
}

#[test]
fn file_is_missing_and_is_present_match_on_availability() {
    let now = &UtcClock(unix(10_000));
    let mut missing = track(1, None, 0, None);
    missing.location = TrackLocation::missing(relative("track-1.flac"));
    let present = track(2, None, 0, None); // available by default

    assert!(track_matches_rule(
        &missing,
        &SmartPlaylistRule::FileIsMissing,
        now
    ));
    assert!(!track_matches_rule(
        &present,
        &SmartPlaylistRule::FileIsMissing,
        now
    ));
    assert!(track_matches_rule(
        &present,
        &SmartPlaylistRule::FileIsPresent,
        now
    ));
    assert!(!track_matches_rule(
        &missing,
        &SmartPlaylistRule::FileIsPresent,
        now
    ));
}

#[test]
fn checked_rule_follows_the_library_flag() {
    let now = &UtcClock(unix(10_000));
    let mut song = track(1, None, 0, None);
    let rule = SmartPlaylistRule::Bool(SmartPlaylistBoolRule {
        field: SmartPlaylistBoolField::Checked,
        equals: false,
    });
    assert!(!track_matches_rule(&song, &rule, now));
    song.checked = false;
    assert!(track_matches_rule(&song, &rule, now));
}

#[test]
fn has_lyrics_bool_rule_uses_non_blank_plain_lyrics() {
    let now = &UtcClock(unix(10_000));
    let mut with_lyrics = track(1, None, 0, None);
    with_lyrics.metadata.lyrics = Some("A lyric line".to_owned());
    let mut blank_lyrics = track(2, None, 0, None);
    blank_lyrics.metadata.lyrics = Some(" \n".to_owned());
    let rule = SmartPlaylistRule::Bool(SmartPlaylistBoolRule {
        field: SmartPlaylistBoolField::HasLyrics,
        equals: true,
    });

    assert!(track_matches_rule(&with_lyrics, &rule, now));
    assert!(!track_matches_rule(&blank_lyrics, &rule, now));
    assert!(!track_matches_rule(&track(3, None, 0, None), &rule, now));
}

#[test]
fn text_contains_is_case_insensitive() {
    let track = track(1, Some("Trip-Hop"), 0, None);
    let rule = SmartPlaylistRule::Text {
        field: SmartPlaylistTextField::Genre,
        operator: SmartPlaylistTextOperator::Contains,
        value: "trip".to_owned(),
    };

    assert!(track_matches_rule(&track, &rule, &UtcClock(unix(2_000))));
}

#[test]
fn text_contains_folds_accents_like_search() {
    let track = track(1, Some("Déjà Vu"), 0, None);
    let rule = SmartPlaylistRule::Text {
        field: SmartPlaylistTextField::Genre,
        operator: SmartPlaylistTextOperator::Contains,
        value: "deja".to_owned(),
    };

    assert!(track_matches_rule(&track, &rule, &UtcClock(unix(2_000))));
}

#[test]
fn comments_rule_reads_every_line_of_the_comments() {
    let mut commented = track(1, None, 0, None);
    commented.metadata.comments = Some("Warm-up set\nEnergy: peak".to_owned());
    let rule = SmartPlaylistRule::Text {
        field: SmartPlaylistTextField::Comments,
        operator: SmartPlaylistTextOperator::Contains,
        value: "energy: PEAK".to_owned(),
    };
    let now = &UtcClock(unix(2_000));

    assert!(track_matches_rule(&commented, &rule, now));
    assert!(!track_matches_rule(&track(2, None, 0, None), &rule, now));
    assert!(track_matches_rule(
        &track(2, None, 0, None),
        &SmartPlaylistRule::TextIsEmpty {
            field: SmartPlaylistTextField::Comments,
        },
        now,
    ));
}

#[test]
fn text_is_not_rejects_exact_match() {
    let track = track(1, Some("Jazz"), 0, None);
    let rule = SmartPlaylistRule::Text {
        field: SmartPlaylistTextField::Genre,
        operator: SmartPlaylistTextOperator::IsNot,
        value: "Jazz".to_owned(),
    };

    assert!(!track_matches_rule(&track, &rule, &UtcClock(unix(2_000))));
}

#[test]
fn missing_text_field_does_not_match_text_rule() {
    let track = track(1, None, 0, None);
    let rule = SmartPlaylistRule::Text {
        field: SmartPlaylistTextField::Genre,
        operator: SmartPlaylistTextOperator::Contains,
        value: "Rock".to_owned(),
    };

    assert!(!track_matches_rule(&track, &rule, &UtcClock(unix(2_000))));
}

#[test]
fn number_greater_than_or_equal_matches_play_count() {
    let track = track(1, Some("Jazz"), 5, None);
    let rule = SmartPlaylistRule::Number {
        field: SmartPlaylistNumberField::PlayCount,
        operator: SmartPlaylistNumberOperator::GreaterThanOrEqual,
        value: 5,
    };

    assert!(track_matches_rule(&track, &rule, &UtcClock(unix(2_000))));
}

#[test]
fn missing_number_field_does_not_match_number_rule() {
    let track = track(1, Some("Jazz"), 0, None);
    let rule = SmartPlaylistRule::Number {
        field: SmartPlaylistNumberField::Year,
        operator: SmartPlaylistNumberOperator::LessThan,
        value: 2000,
    };

    assert!(!track_matches_rule(&track, &rule, &UtcClock(unix(2_000))));
}

#[test]
fn number_is_empty_matches_only_missing_numeric_field() {
    let with_year = track(1, Some("Jazz"), 0, Some(1999));
    let without_year = track(2, Some("Jazz"), 0, None);
    let rule = SmartPlaylistRule::NumberIsEmpty {
        field: SmartPlaylistNumberField::Year,
    };

    assert!(!track_matches_rule(
        &with_year,
        &rule,
        &UtcClock(unix(2_000))
    ));
    assert!(track_matches_rule(
        &without_year,
        &rule,
        &UtcClock(unix(2_000))
    ));
}

#[test]
fn number_is_present_matches_only_populated_numeric_field() {
    let with_year = track(1, Some("Jazz"), 0, Some(1999));
    let without_year = track(2, Some("Jazz"), 0, None);
    let rule = SmartPlaylistRule::NumberIsPresent {
        field: SmartPlaylistNumberField::Year,
    };

    assert!(track_matches_rule(
        &with_year,
        &rule,
        &UtcClock(unix(2_000))
    ));
    assert!(!track_matches_rule(
        &without_year,
        &rule,
        &UtcClock(unix(2_000))
    ));
}

#[test]
fn rating_rule_uses_rating_stars() {
    let mut track = track(1, Some("Jazz"), 0, None);
    track.rating = Rating::new(4).expect("valid rating");
    let rule = SmartPlaylistRule::Rating {
        operator: SmartPlaylistNumberOperator::GreaterThanOrEqual,
        value: Rating::new(4).expect("valid rating"),
    };

    assert!(track_matches_rule(&track, &rule, &UtcClock(unix(2_000))));
}

#[test]
fn date_in_last_uses_injected_clock() {
    let mut track = track(1, Some("Jazz"), 0, None);
    track.statistics.last_played_at = Some(unix(900_000));
    let rule = SmartPlaylistRule::DateInLast {
        field: SmartPlaylistDateField::LastPlayed,
        days: NonZeroU32::new(2).expect("positive days"),
    };

    let now_inside_window = &UtcClock(unix(900_000 + 86_400));
    let now_outside_window = &UtcClock(unix(900_000 + 5 * 86_400));

    assert!(track_matches_rule(&track, &rule, now_inside_window));
    assert!(!track_matches_rule(&track, &rule, now_outside_window));
}

#[test]
fn date_not_in_last_treats_missing_date_as_matching() {
    let track = track(1, Some("Jazz"), 0, None);
    let rule = SmartPlaylistRule::DateNotInLast {
        field: SmartPlaylistDateField::LastPlayed,
        days: NonZeroU32::new(7).expect("positive days"),
    };

    assert!(track_matches_rule(&track, &rule, &UtcClock(unix(2_000))));
}

#[test]
fn match_all_requires_every_rule_to_match() {
    let track = track(1, Some("Jazz"), 5, Some(1995));
    let rules = SmartPlaylistRuleSet {
        match_kind: SmartPlaylistMatchKind::All,
        rules: vec![
            SmartPlaylistRule::Text {
                field: SmartPlaylistTextField::Genre,
                operator: SmartPlaylistTextOperator::Is,
                value: "Jazz".to_owned(),
            },
            SmartPlaylistRule::Number {
                field: SmartPlaylistNumberField::Year,
                operator: SmartPlaylistNumberOperator::LessThan,
                value: 2000,
            },
        ],
        limit: None,
    };

    assert!(SmartPlaylistMatcher::new(&rules, &UtcClock(unix(2_000))).matches(&track));
}

#[test]
fn match_any_passes_when_one_rule_matches() {
    let track = track(1, Some("Jazz"), 0, Some(2010));
    let rules = SmartPlaylistRuleSet {
        match_kind: SmartPlaylistMatchKind::Any,
        rules: vec![
            SmartPlaylistRule::Text {
                field: SmartPlaylistTextField::Genre,
                operator: SmartPlaylistTextOperator::Is,
                value: "Jazz".to_owned(),
            },
            SmartPlaylistRule::Number {
                field: SmartPlaylistNumberField::Year,
                operator: SmartPlaylistNumberOperator::LessThan,
                value: 2000,
            },
        ],
        limit: None,
    };

    assert!(SmartPlaylistMatcher::new(&rules, &UtcClock(unix(2_000))).matches(&track));
}

#[test]
fn empty_rule_set_matches_nothing() {
    let track = track(1, Some("Jazz"), 0, None);
    let rules = SmartPlaylistRuleSet {
        match_kind: SmartPlaylistMatchKind::All,
        rules: Vec::new(),
        limit: None,
    };

    assert!(!SmartPlaylistMatcher::new(&rules, &UtcClock(unix(2_000))).matches(&track));
}

#[test]
fn limit_truncates_to_count_after_sorting_by_play_count() {
    let mut tracks = vec![
        track(1, Some("Jazz"), 10, None),
        track(2, Some("Jazz"), 1, None),
        track(3, Some("Jazz"), 5, None),
        track(4, Some("Jazz"), 7, None),
    ];
    for (index, value) in [10_u64, 1, 5, 7].iter().enumerate() {
        tracks[index].statistics.play_count = *value;
    }

    let rules = SmartPlaylistRuleSet {
        match_kind: SmartPlaylistMatchKind::All,
        rules: vec![SmartPlaylistRule::Text {
            field: SmartPlaylistTextField::Genre,
            operator: SmartPlaylistTextOperator::Is,
            value: "Jazz".to_owned(),
        }],
        limit: Some(SmartPlaylistLimit {
            count: NonZeroU32::new(2).expect("positive count"),
            selection: SmartPlaylistLimitSelection::MostOftenPlayed,
        }),
    };

    let matched = matching_tracks(&tracks, &rules, &UtcClock(unix(2_000)));
    let matched_ids: Vec<i64> = matched.iter().map(|track| track.id.get()).collect();

    assert_eq!(matched_ids, vec![1, 4]);
}

#[test]
fn limit_sorted_by_title_folds_accents_like_search() {
    let mut tracks = vec![
        track(1, Some("Jazz"), 0, None),
        track(2, Some("Jazz"), 0, None),
    ];
    tracks[0].metadata.title = Some("Éclair".to_owned());
    tracks[1].metadata.title = Some("Zebra".to_owned());

    let rules = SmartPlaylistRuleSet {
        match_kind: SmartPlaylistMatchKind::All,
        rules: vec![SmartPlaylistRule::Text {
            field: SmartPlaylistTextField::Genre,
            operator: SmartPlaylistTextOperator::Is,
            value: "Jazz".to_owned(),
        }],
        limit: Some(SmartPlaylistLimit {
            count: NonZeroU32::new(1).expect("positive count"),
            selection: SmartPlaylistLimitSelection::TitleAscending,
        }),
    };

    let matched = matching_tracks(&tracks, &rules, &UtcClock(unix(2_000)));
    let matched_ids: Vec<i64> = matched.iter().map(|track| track.id.get()).collect();

    assert_eq!(matched_ids, vec![1]);
}

#[test]
fn limit_sorted_by_most_recently_added_puts_newer_first() {
    let mut tracks = vec![
        track(1, Some("Jazz"), 0, None),
        track(2, Some("Jazz"), 0, None),
        track(3, Some("Jazz"), 0, None),
    ];
    tracks[0].statistics.date_added_at = Some(unix(100));
    tracks[1].statistics.date_added_at = Some(unix(300));
    tracks[2].statistics.date_added_at = Some(unix(200));

    let rules = SmartPlaylistRuleSet {
        match_kind: SmartPlaylistMatchKind::All,
        rules: vec![SmartPlaylistRule::Text {
            field: SmartPlaylistTextField::Genre,
            operator: SmartPlaylistTextOperator::Is,
            value: "Jazz".to_owned(),
        }],
        limit: Some(SmartPlaylistLimit {
            count: NonZeroU32::new(3).expect("positive count"),
            selection: SmartPlaylistLimitSelection::MostRecentlyAdded,
        }),
    };

    let matched = matching_tracks(&tracks, &rules, &UtcClock(unix(2_000)));
    let matched_ids: Vec<i64> = matched.iter().map(|track| track.id.get()).collect();

    assert_eq!(matched_ids, vec![2, 3, 1]);
}

#[test]
fn random_limit_order_is_seeded_by_the_injected_clock() {
    let tracks = vec![
        track(1, Some("Jazz"), 0, None),
        track(2, Some("Jazz"), 0, None),
        track(3, Some("Jazz"), 0, None),
        track(4, Some("Jazz"), 0, None),
        track(5, Some("Jazz"), 0, None),
    ];
    let rules = SmartPlaylistRuleSet {
        match_kind: SmartPlaylistMatchKind::All,
        rules: vec![SmartPlaylistRule::Text {
            field: SmartPlaylistTextField::Genre,
            operator: SmartPlaylistTextOperator::Is,
            value: "Jazz".to_owned(),
        }],
        limit: Some(SmartPlaylistLimit {
            count: NonZeroU32::new(5).expect("positive count"),
            selection: SmartPlaylistLimitSelection::Random,
        }),
    };

    let first = matching_tracks(&tracks, &rules, &UtcClock(unix(2_000)));
    let second = matching_tracks(&tracks, &rules, &UtcClock(unix(2_000)));
    let later = matching_tracks(&tracks, &rules, &UtcClock(unix(2_001)));
    let first_ids: Vec<i64> = first.iter().map(|track| track.id.get()).collect();
    let second_ids: Vec<i64> = second.iter().map(|track| track.id.get()).collect();
    let later_ids: Vec<i64> = later.iter().map(|track| track.id.get()).collect();

    assert_eq!(first_ids, second_ids);
    assert_ne!(first_ids, vec![1, 2, 3, 4, 5]);
    assert_ne!(first_ids, later_ids);
}

fn date_rule_track(date_added_unix: u64) -> Track {
    let mut track = track(1, None, 0, None);
    track.statistics.date_added_at = Some(unix(date_added_unix));
    track
}

fn calendar_date(text: &str) -> CalendarDate {
    CalendarDate::parse_iso(text).expect("a valid date")
}

/// 2024-01-01T00:00:00Z.
const NEW_YEAR_2024_UTC: u64 = 1_704_067_200;

#[test]
fn before_a_day_means_on_an_earlier_day_in_the_users_calendar() {
    // In Paris (UTC+1), 00:30 on January 1 is 23:30 UTC on December 31:
    // the library shows that track as added on January 1.
    let paris = ZonedClock {
        now: unix(NEW_YEAR_2024_UTC + 30 * 86_400),
        offset_hours: 1,
    };
    let rule = SmartPlaylistRule::DateBefore {
        field: SmartPlaylistDateField::DateAdded,
        date: calendar_date("2024-01-01"),
    };
    let added_just_after_local_midnight = date_rule_track(NEW_YEAR_2024_UTC - 30 * 60);
    let added_late_on_new_years_eve = date_rule_track(NEW_YEAR_2024_UTC - 90 * 60);

    assert!(!track_matches_rule(
        &added_just_after_local_midnight,
        &rule,
        &paris
    ));
    assert!(track_matches_rule(
        &added_late_on_new_years_eve,
        &rule,
        &paris
    ));
}

#[test]
fn after_a_day_means_on_a_later_day_in_the_users_calendar() {
    let utc = UtcClock(unix(NEW_YEAR_2024_UTC + 30 * 86_400));
    let rule = SmartPlaylistRule::DateAfter {
        field: SmartPlaylistDateField::DateAdded,
        date: calendar_date("2024-01-01"),
    };
    let late_on_the_day = date_rule_track(NEW_YEAR_2024_UTC + 86_400 - 1);
    let first_instant_of_the_next_day = date_rule_track(NEW_YEAR_2024_UTC + 86_400);

    assert!(!track_matches_rule(&late_on_the_day, &rule, &utc));
    assert!(track_matches_rule(
        &first_instant_of_the_next_day,
        &rule,
        &utc
    ));
}

#[test]
fn nothing_is_after_the_last_supported_day() {
    let utc = UtcClock(unix(NEW_YEAR_2024_UTC));
    let rule = SmartPlaylistRule::DateAfter {
        field: SmartPlaylistDateField::DateAdded,
        date: calendar_date("9999-12-31"),
    };

    assert!(!track_matches_rule(
        &date_rule_track(u64::from(u32::MAX) * 100),
        &rule,
        &utc
    ));
}

/// A calendar whose offset steps back across midnight, as St. John's did
/// on 2009-11-01: from 00:01 at 02:31 UTC back to 23:01 the evening
/// before.
struct SteppedBackCalendar;

/// 2009-11-01T02:31:00Z.
const STEP_BACK_UTC: u64 = 1_257_042_660;

impl Calendar for SteppedBackCalendar {
    fn date_of(&self, instant: SystemTime) -> CalendarDate {
        let offset = if instant < unix(STEP_BACK_UTC) {
            -9_000
        } else {
            -12_600
        };
        CalendarDate::of_instant(instant, offset)
    }
}

struct SteppedBackClock;

impl Clock for SteppedBackClock {
    fn now(&self) -> SystemTime {
        unix(STEP_BACK_UTC + 86_400)
    }

    fn calendar(&self) -> Arc<dyn Calendar> {
        Arc::new(SteppedBackCalendar)
    }
}

#[test]
fn a_date_on_a_day_the_clock_stepped_back_into_is_on_that_day() {
    // At 02:31 UTC the clock reads October 31, 23:01, after having read
    // November 1 for a minute.
    let after_the_step = date_rule_track(STEP_BACK_UTC);
    let before = SmartPlaylistRule::DateBefore {
        field: SmartPlaylistDateField::DateAdded,
        date: calendar_date("2009-11-01"),
    };
    let after = SmartPlaylistRule::DateAfter {
        field: SmartPlaylistDateField::DateAdded,
        date: calendar_date("2009-10-31"),
    };

    assert!(track_matches_rule(
        &after_the_step,
        &before,
        &SteppedBackClock
    ));
    assert!(!track_matches_rule(
        &after_the_step,
        &after,
        &SteppedBackClock
    ));
}

/// A clock a second later each time it is read, which counts the
/// calendars it hands out.
#[derive(Default)]
struct TickingClock {
    reads: AtomicU64,
    calendars_read: AtomicU64,
}

impl Clock for TickingClock {
    fn now(&self) -> SystemTime {
        unix(1_000_000 + self.reads.fetch_add(1, Ordering::Relaxed))
    }

    fn calendar(&self) -> Arc<dyn Calendar> {
        self.calendars_read.fetch_add(1, Ordering::Relaxed);
        Arc::new(FixedOffsetCalendar::UTC)
    }
}

#[test]
fn every_rule_of_a_pass_reads_the_same_present() {
    let days = NonZeroU32::new(1).expect("positive days");
    let rules = SmartPlaylistRuleSet {
        match_kind: SmartPlaylistMatchKind::All,
        rules: vec![
            SmartPlaylistRule::DateInLast {
                field: SmartPlaylistDateField::LastPlayed,
                days,
            },
            SmartPlaylistRule::DateNotInLast {
                field: SmartPlaylistDateField::LastPlayed,
                days,
            },
        ],
        limit: None,
    };
    let matcher = SmartPlaylistMatcher::new(&rules, &TickingClock::default());

    // Around the window's edge, a track played inside one reading's
    // window but outside a later one's would match both rules.
    for seconds in 1_000_000 - 86_400 - 5..1_000_000 - 86_400 + 5 {
        let mut played = track(1, None, 0, None);
        played.statistics.last_played_at = Some(unix(seconds));
        assert!(!matcher.matches(&played), "played at {seconds}");
    }
}

#[test]
fn a_pass_reads_the_users_calendar_once_for_every_track() {
    let rules = SmartPlaylistRuleSet {
        match_kind: SmartPlaylistMatchKind::All,
        rules: vec![SmartPlaylistRule::DateBefore {
            field: SmartPlaylistDateField::DateAdded,
            date: CalendarDate::new(2024, 1, 1).expect("a valid date"),
        }],
        limit: None,
    };
    let tracks = [
        track(1, None, 0, None),
        track(2, None, 0, None),
        track(3, None, 0, None),
    ];
    let clock = TickingClock::default();

    let matcher = SmartPlaylistMatcher::new(&rules, &clock);
    for track in &tracks {
        assert!(matcher.matches(track));
    }

    assert_eq!(clock.calendars_read.load(Ordering::Relaxed), 1);
}

fn played_at(id: i64, seconds: Option<u64>) -> Track {
    let mut track = track(id, Some("Jazz"), 0, None);
    track.statistics.last_played_at = seconds.map(unix);
    track
}

fn played_rule(in_last: bool, days: u32) -> SmartPlaylistRule {
    let field = SmartPlaylistDateField::LastPlayed;
    let days = NonZeroU32::new(days).expect("positive days");
    if in_last {
        SmartPlaylistRule::DateInLast { field, days }
    } else {
        SmartPlaylistRule::DateNotInLast { field, days }
    }
}

fn rule_set(rules: Vec<SmartPlaylistRule>) -> SmartPlaylistRuleSet {
    SmartPlaylistRuleSet {
        match_kind: SmartPlaylistMatchKind::Any,
        rules,
        limit: None,
    }
}

#[test]
fn a_relative_verdict_changes_the_instant_the_window_passes_the_date() {
    let track = played_at(1, Some(900_000));
    for in_last in [true, false] {
        let rules = rule_set(vec![played_rule(in_last, 2)]);
        let changes_at = SmartPlaylistMatcher::new(&rules, &UtcClock(unix(950_000)))
            .verdict_changes_at(&track)
            .expect("the date is in the window");
        let before =
            SmartPlaylistMatcher::new(&rules, &UtcClock(changes_at - Duration::from_nanos(1)));
        let after = SmartPlaylistMatcher::new(&rules, &UtcClock(changes_at));

        assert_eq!(before.matches(&track), in_last);
        assert_eq!(after.matches(&track), !in_last);
    }
}

#[test]
fn a_selection_changes_when_its_first_track_leaves_a_window() {
    let rules = rule_set(vec![played_rule(true, 10), played_rule(false, 2)]);
    let tracks = [
        // Inside both windows: leaves the two-day one first.
        played_at(1, Some(10_000_000)),
        // Inside the ten-day window only.
        played_at(2, Some(10_000_000 - 5 * 86_400)),
        // Before both windows, and never played: time cannot move them.
        played_at(3, Some(10_000_000 - 20 * 86_400)),
        played_at(4, None),
    ];
    let matcher = SmartPlaylistMatcher::new(&rules, &UtcClock(unix(10_000_000)));
    let first_exit = unix(10_000_000 + 2 * 86_400) + Duration::from_nanos(1);

    assert_eq!(matcher.verdict_changes_at(&tracks[0]), Some(first_exit));
    assert_eq!(
        matcher.verdict_changes_at(&tracks[1]),
        Some(unix(10_000_000 + 5 * 86_400) + Duration::from_nanos(1))
    );
    assert_eq!(matcher.verdict_changes_at(&tracks[2]), None);
    assert_eq!(matcher.verdict_changes_at(&tracks[3]), None);
    assert_eq!(matcher.selection_changes_at(&tracks), Some(first_exit));
    assert_eq!(matcher.selection_changes_at(&tracks[2..]), None);
}

#[test]
fn a_selection_without_relative_rules_never_changes_with_time() {
    let rules = rule_set(vec![SmartPlaylistRule::DateIsPresent {
        field: SmartPlaylistDateField::LastPlayed,
    }]);
    let matcher = SmartPlaylistMatcher::new(&rules, &UtcClock(unix(10_000_000)));

    assert_eq!(
        matcher.selection_changes_at(&[played_at(1, Some(999_999))]),
        None
    );
}

#[test]
fn selects_track_at_agrees_with_select_for_every_deterministic_limit_and_omits_random() {
    let clock = UtcClock(unix(10_000_000));
    let make = |id: i64,
                title: Option<&str>,
                artist: Option<&str>,
                album: Option<&str>,
                genre: Option<&str>,
                rating: u8,
                plays: u64,
                played: Option<u64>,
                added: Option<u64>| {
        let mut t = track(id, genre, plays, Some(2020));
        t.metadata.title = title.map(str::to_owned);
        t.metadata.artist = artist.map(str::to_owned);
        t.metadata.album = album.map(str::to_owned);
        t.rating = Rating::new(rating).expect("valid rating");
        t.statistics.last_played_at = played.map(unix);
        t.statistics.date_added_at = added.map(unix);
        t
    };

    // Include ties in every field, accents/case differences, None values,
    // and non-matching tracks interleaved so stable tie-breaking is exercised.
    let tracks = vec![
        make(
            1,
            Some("Été"),
            Some("Beta"),
            Some("B"),
            Some("Rock"),
            5,
            10,
            Some(500),
            Some(200),
        ),
        make(
            2,
            Some("ete"),
            Some("alpha"),
            Some("A"),
            Some("Rock"),
            5,
            10,
            Some(500),
            Some(200),
        ),
        make(
            3,
            Some("Alpha"),
            Some("Alpha"),
            None,
            Some("Jazz"),
            5,
            99,
            Some(900),
            Some(900),
        ),
        make(
            4,
            None,
            Some("gamma"),
            Some("C"),
            Some("Rock"),
            3,
            2,
            None,
            None,
        ),
        make(
            5,
            Some("Delta"),
            None,
            Some("B"),
            Some("Rock"),
            4,
            10,
            Some(100),
            Some(400),
        ),
        make(
            6,
            Some("Charlie"),
            Some("Beta"),
            Some("A"),
            Some("Rock"),
            5,
            1,
            Some(800),
            Some(100),
        ),
    ];
    let rock_rule = vec![SmartPlaylistRule::Text {
        field: SmartPlaylistTextField::Genre,
        operator: SmartPlaylistTextOperator::Is,
        value: "rock".to_owned(),
    }];

    // Unlimited: matches exactly the Rock tracks.
    let unlimited = SmartPlaylistRuleSet {
        match_kind: SmartPlaylistMatchKind::All,
        rules: rock_rule.clone(),
        limit: None,
    };
    let unlimited_matcher = SmartPlaylistMatcher::new(&unlimited, &clock);
    for (idx, t) in tracks.iter().enumerate() {
        assert_eq!(
            unlimited_matcher.selects_track_at(&tracks, idx),
            t.metadata.genre.as_deref() == Some("Rock"),
            "unlimited track {}",
            t.id.get()
        );
    }
    assert!(!unlimited_matcher.selects_track_at(&tracks, tracks.len()));

    // Random-limited: always false even for matching tracks.
    let random = SmartPlaylistRuleSet {
        match_kind: SmartPlaylistMatchKind::All,
        rules: rock_rule.clone(),
        limit: Some(SmartPlaylistLimit {
            count: NonZeroU32::new(3).expect("positive"),
            selection: SmartPlaylistLimitSelection::Random,
        }),
    };
    let random_matcher = SmartPlaylistMatcher::new(&random, &clock);
    for idx in 0..tracks.len() {
        assert!(!random_matcher.selects_track_at(&tracks, idx));
    }

    // Every deterministic limit selection must match `select` bit-for-bit
    // across every track and cutoff size.
    let deterministic = [
        SmartPlaylistLimitSelection::TitleAscending,
        SmartPlaylistLimitSelection::ArtistAscending,
        SmartPlaylistLimitSelection::AlbumAscending,
        SmartPlaylistLimitSelection::GenreAscending,
        SmartPlaylistLimitSelection::HighestRating,
        SmartPlaylistLimitSelection::LowestRating,
        SmartPlaylistLimitSelection::MostRecentlyPlayed,
        SmartPlaylistLimitSelection::LeastRecentlyPlayed,
        SmartPlaylistLimitSelection::MostOftenPlayed,
        SmartPlaylistLimitSelection::LeastOftenPlayed,
        SmartPlaylistLimitSelection::MostRecentlyAdded,
        SmartPlaylistLimitSelection::LeastRecentlyAdded,
    ];
    for selection in deterministic {
        for count in [1, 2, 3, 5] {
            let rules = SmartPlaylistRuleSet {
                match_kind: SmartPlaylistMatchKind::All,
                rules: rock_rule.clone(),
                limit: Some(SmartPlaylistLimit {
                    count: NonZeroU32::new(count).expect("positive"),
                    selection,
                }),
            };
            let matcher = SmartPlaylistMatcher::new(&rules, &clock);
            let selected_ids: Vec<TrackId> =
                matcher.select(&tracks).into_iter().map(|t| t.id).collect();
            for (idx, t) in tracks.iter().enumerate() {
                assert_eq!(
                    matcher.selects_track_at(&tracks, idx),
                    selected_ids.contains(&t.id),
                    "mismatch for {selection:?} limit {count} on track {}",
                    t.id.get()
                );
            }
        }
    }
}
