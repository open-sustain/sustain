// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! `sustain agent edit`: change track fields from what the agent read.
//!
//! Each line names a track, what the agent read of some of its fields
//! (`expect`) and what to give them (`set`). Every field is judged on its
//! own against what the library holds now: already as `set`, it is done;
//! as `expect`, it changes; anything else refuses the whole line, as the
//! track changed since the agent read it. A line spans several runtime
//! commands, so a run cut short can leave a line partly applied; judged
//! this way, running it again finishes the line instead of refusing it.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value as Json, json};
use sustain_app_runtime::{
    ApplicationCommand, ApplicationRuntime, FieldChange, MetadataChange, PlaybackRange, Track,
    TrackId, TrackPlaybackOptions, TrackPlaybackOptionsChange,
};

use crate::fields::{Assignment, Field};
use crate::input::{self, Object};
use crate::report::{ExitStatus, InputProblem, Ran, Report, error_name};
use crate::undo::UndoLog;
use crate::value::Value;

/// One line of input: what to change of one track.
#[derive(Debug)]
pub(crate) struct EditLine {
    pub(crate) line: usize,
    pub(crate) track_id: TrackId,
    /// In field order, each field once.
    pub(crate) edits: Vec<FieldEdit>,
}

#[derive(Debug)]
pub(crate) struct FieldEdit {
    /// What the agent read the field to hold.
    pub(crate) expect: Value,
    pub(crate) assignment: Assignment,
}

/// One field a line changes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Change {
    pub(crate) field: Field,
    pub(crate) before: Value,
    pub(crate) after: Value,
}

#[derive(Debug)]
pub(crate) enum Verdict {
    /// Make `changes` through `commands`.
    Apply {
        changes: Vec<Change>,
        commands: Vec<ApplicationCommand>,
    },
    /// Every field already holds what the line gives it.
    AlreadyApplied,
    Refused(Refusal),
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum Refusal {
    /// These fields hold neither what the agent read nor what it asked for.
    Changed(Vec<Conflict>),
    /// These fields are written to the track's file tags, and its file is
    /// missing.
    FileMissing(Vec<Field>),
    /// The start and stop would leave nothing of the track to play.
    EmptyPlaybackRange { start: Value, stop: Value },
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct Conflict {
    pub(crate) field: Field,
    pub(crate) expected: Value,
    pub(crate) current: Value,
}

/// The lines of `input`, or every problem found in them.
pub(crate) fn parse(input: &str) -> Result<Vec<EditLine>, Vec<InputProblem>> {
    let mut lines = Vec::new();
    let mut problems = Vec::new();
    let mut first_line_of_track = BTreeMap::new();
    for (line, object) in input::objects(input) {
        match object.and_then(|object| edit_line(line, &object)) {
            Ok(edit) => match first_line_of_track.insert(edit.track_id, line) {
                Some(first) => problems.push(InputProblem::at(
                    line,
                    format!(
                        "changes track {} again, as line {first} does: one line per track",
                        edit.track_id.get()
                    ),
                )),
                None => lines.push(edit),
            },
            Err(problem) => problems.push(problem),
        }
    }
    if lines.is_empty() && problems.is_empty() {
        problems.push(InputProblem {
            line: None,
            message: "the input holds no line to apply".to_owned(),
        });
    }
    if problems.is_empty() {
        Ok(lines)
    } else {
        Err(problems)
    }
}

fn edit_line(line: usize, object: &Object) -> Result<EditLine, InputProblem> {
    input::only_keys(line, object, &["id", "expect", "set"])?;
    let id = object
        .get("id")
        .ok_or_else(|| InputProblem::at(line, "has no 'id'"))?;
    let track_id = input::track_id(line, "id", id)?;
    let expect = fields_object(line, object, "expect")?;
    let set = fields_object(line, object, "set")?;
    if set.is_empty() {
        return Err(InputProblem::at(line, "'set' changes no field"));
    }
    if let Some(name) = expect.keys().find(|name| !set.contains_key(*name)) {
        return Err(InputProblem::at(
            line,
            format!("'expect' names '{name}', which 'set' does not change"),
        ));
    }
    let mut edits = set
        .iter()
        .map(|(name, set)| {
            let field = Field::named(name).ok_or_else(|| {
                InputProblem::at(
                    line,
                    format!(
                        "'{name}' is not a field an agent can change; `sustain agent schema` lists them"
                    ),
                )
            })?;
            let expect = expect.get(name).ok_or_else(|| {
                InputProblem::at(
                    line,
                    format!("'expect' does not say what '{name}' holds now"),
                )
            })?;
            let expect = Value::from_json(expect)
                .and_then(|value| field.check_expected(&value).map(|()| value))
                .map_err(|problem| InputProblem::at(line, format!("expect.{name} {problem}")))?;
            let assignment = Value::from_json(set)
                .and_then(|value| field.assignment(&value))
                .map_err(|problem| InputProblem::at(line, format!("set.{name} {problem}")))?;
            Ok(FieldEdit { expect, assignment })
        })
        .collect::<Result<Vec<_>, _>>()?;
    edits.sort_by_key(|edit| edit.assignment.field());
    Ok(EditLine {
        line,
        track_id,
        edits,
    })
}

fn fields_object<'a>(
    line: usize,
    object: &'a Object,
    key: &str,
) -> Result<&'a Map<String, Json>, InputProblem> {
    match object.get(key) {
        Some(Json::Object(fields)) => Ok(fields),
        Some(_) => Err(InputProblem::at(
            line,
            format!("'{key}' must be an object of fields"),
        )),
        None => Err(InputProblem::at(line, format!("has no '{key}'"))),
    }
}

/// Judge `edit` against `track` as the library holds it, and how it plays.
pub(crate) fn judge(edit: &EditLine, track: &Track, options: &TrackPlaybackOptions) -> Verdict {
    let mut conflicts = Vec::new();
    let mut pending = Vec::new();
    let mut done = Vec::new();
    for field_edit in &edit.edits {
        let field = field_edit.assignment.field();
        let current = field.current(track, options);
        let after = field_edit.assignment.value();
        if current == after {
            done.push(&field_edit.assignment);
            continue;
        }
        if current == field_edit.expect {
            pending.push((field_edit, current));
        } else {
            conflicts.push(Conflict {
                field,
                expected: field_edit.expect.clone(),
                current,
            });
        }
    }
    if !conflicts.is_empty() {
        return Verdict::Refused(Refusal::Changed(conflicts));
    }
    if pending.is_empty() {
        return Verdict::AlreadyApplied;
    }
    if track.location.is_missing() {
        let writing_tags: Vec<Field> = pending
            .iter()
            .map(|(field_edit, _)| field_edit.assignment.field())
            .filter(|field| field.writes_tags())
            .collect();
        if !writing_tags.is_empty() {
            return Verdict::Refused(Refusal::FileMissing(writing_tags));
        }
    }
    let mut assignments: Vec<&Assignment> = pending
        .iter()
        .map(|(field_edit, _)| &field_edit.assignment)
        .collect();
    // A sort name already as the line gives it would follow the name the
    // line changes, so it is given again, to stay as asked.
    let follows_a_change = |assignment: &&Assignment| {
        assignment.field().sort_name_of().is_some_and(|name| {
            pending
                .iter()
                .any(|(field_edit, _)| field_edit.assignment.field() == name)
        })
    };
    assignments.extend(done.into_iter().filter(follows_a_change));
    match commands(edit.track_id, track, options, &assignments) {
        Ok(commands) => Verdict::Apply {
            changes: pending
                .into_iter()
                .map(|(field_edit, before)| Change {
                    field: field_edit.assignment.field(),
                    before,
                    after: field_edit.assignment.value(),
                })
                .collect(),
            commands,
        },
        Err(refusal) => Verdict::Refused(refusal),
    }
}

/// The runtime commands that make `assignments` to the track, in an
/// order that leaves the one that may move its file last.
fn commands(
    track_id: TrackId,
    track: &Track,
    options: &TrackPlaybackOptions,
    assignments: &[&Assignment],
) -> Result<Vec<ApplicationCommand>, Refusal> {
    let mut metadata = MetadataChange::default();
    let mut rating = None;
    let mut checked = None;
    let mut date_added = None;
    let mut statistics = track.statistics.clone();
    let mut playback = TrackPlaybackOptionsChange::default();
    let (mut start, mut stop) = (options.range.start(), options.range.stop());
    let mut range_assigned = false;
    for assignment in assignments {
        match (*assignment).clone() {
            Assignment::Title(text) => metadata.title = change(text),
            Assignment::Artist(text) => metadata.artist = change(text),
            Assignment::Album(text) => metadata.album = change(text),
            Assignment::AlbumArtist(text) => metadata.album_artist = change(text),
            Assignment::Composer(text) => metadata.composer = change(text),
            Assignment::Grouping(text) => metadata.grouping = change(text),
            Assignment::Genre(text) => metadata.genre = change(text),
            Assignment::TrackNumber(number) => metadata.track_number = change(number),
            Assignment::TrackTotal(number) => metadata.track_total = change(number),
            Assignment::DiscNumber(number) => metadata.disc_number = change(number),
            Assignment::DiscTotal(number) => metadata.disc_total = change(number),
            Assignment::Year(year) => metadata.year = change(year),
            Assignment::Compilation(compilation) => metadata.compilation = change(compilation),
            Assignment::Bpm(bpm) => metadata.bpm = change(bpm),
            Assignment::Key(key) => metadata.key = change(key),
            Assignment::Comments(text) => metadata.comments = change(text),
            Assignment::Lyrics(text) => metadata.lyrics = change(text),
            Assignment::TitleSort(text) => metadata.title_sort = change(text),
            Assignment::ArtistSort(text) => metadata.artist_sort = change(text),
            Assignment::AlbumSort(text) => metadata.album_sort = change(text),
            Assignment::AlbumArtistSort(text) => metadata.album_artist_sort = change(text),
            Assignment::ComposerSort(text) => metadata.composer_sort = change(text),
            Assignment::Rating(stars) => rating = Some(stars),
            Assignment::Checked(flag) => checked = Some(flag),
            Assignment::DateAdded(at) => date_added = Some(at),
            Assignment::PlayCount(count) => statistics.play_count = count,
            Assignment::SkipCount(count) => statistics.skip_count = count,
            Assignment::LastPlayed(at) => statistics.last_played_at = at,
            Assignment::LastSkipped(at) => statistics.last_skipped_at = at,
            Assignment::VolumeAdjustment(adjustment) => {
                playback.volume_adjustment = Some(adjustment);
            }
            Assignment::Start(offset) => {
                start = offset;
                range_assigned = true;
            }
            Assignment::Stop(offset) => {
                stop = offset;
                range_assigned = true;
            }
            Assignment::SkipWhenShuffling(flag) => playback.skip_when_shuffling = Some(flag),
        }
    }
    if range_assigned {
        playback.range =
            Some(
                PlaybackRange::new(start, stop).ok_or_else(|| Refusal::EmptyPlaybackRange {
                    start: Assignment::Start(start).value(),
                    stop: Assignment::Stop(stop).value(),
                })?,
            );
    }

    let mut commands = Vec::new();
    if !playback.is_empty() {
        commands.push(ApplicationCommand::ChangeTrackPlaybackOptions {
            track_ids: vec![track_id],
            change: playback,
        });
    }
    if let Some(checked) = checked {
        commands.push(ApplicationCommand::SetTracksChecked {
            track_ids: vec![track_id],
            checked,
        });
    }
    if let Some(date_added) = date_added {
        commands.push(ApplicationCommand::SetDateAdded {
            track_ids: vec![track_id],
            date_added,
        });
    }
    if statistics != track.statistics {
        commands.push(ApplicationCommand::SetPlayStatistics {
            track_id,
            play_count: statistics.play_count,
            skip_count: statistics.skip_count,
            last_played_at: statistics.last_played_at,
            last_skipped_at: statistics.last_skipped_at,
        });
    }
    if let Some(rating) = rating {
        commands.push(ApplicationCommand::SetRating { track_id, rating });
    }
    if metadata != MetadataChange::default() {
        commands.push(ApplicationCommand::UpdateMetadata {
            track_id,
            change: Box::new(metadata),
        });
    }
    Ok(commands)
}

fn change<T>(value: Option<T>) -> FieldChange<T> {
    value.map_or(FieldChange::Clear, FieldChange::Set)
}

/// Apply `lines` to the library, or only say what they would do.
pub(crate) fn run(
    lines: &[EditLine],
    runtime: &mut ApplicationRuntime,
    dry_run: bool,
    undo: &mut UndoLog,
) -> Result<Ran, Report> {
    let mut problems = Vec::new();
    let mut verdicts = Vec::new();
    for edit in lines {
        match runtime.library_track(edit.track_id) {
            Some(track) => {
                let options = runtime.track_playback_options(edit.track_id);
                verdicts.push((edit, judge(edit, track, &options)));
            }
            None => problems.push(InputProblem::at(
                edit.line,
                format!("no track has id {}", edit.track_id.get()),
            )),
        }
    }
    if !problems.is_empty() {
        return Err(Report::invalid_input(&problems));
    }

    let mut done = 0_usize;
    let mut retagged = BTreeSet::new();
    let mut already_applied = 0_usize;
    let mut refused = Vec::new();
    let mut failed = Vec::new();
    let mut planned = Vec::new();
    let mut stopped = None;
    for (edit, verdict) in verdicts {
        match verdict {
            Verdict::AlreadyApplied => already_applied += 1,
            Verdict::Refused(refusal) => refused.push(refusal_json(edit, &refusal)),
            Verdict::Apply { changes, commands } => {
                if dry_run {
                    planned.extend(changes.iter().map(|change| {
                        json!({
                            "line": edit.line,
                            "id": edit.track_id.get(),
                            "field": change.field.name(),
                            "before": change.before.to_json(),
                            "after": change.after.to_json(),
                        })
                    }));
                    done += 1;
                    continue;
                }
                // Written ahead of the change, so a run cut short still
                // leaves what undoes what it changed.
                if let Err(error) = undo.record(edit.track_id, &changes) {
                    stopped = Some(json!({
                        "line": edit.line,
                        "reason": format!("the undo file could not be written: {error}"),
                    }));
                    break;
                }
                if changes.iter().any(|change| change.field.writes_tags()) {
                    retagged.insert(edit.track_id);
                }
                match apply(runtime, commands) {
                    Ok(()) => done += 1,
                    Err(error) => failed.push(json!({
                        "line": edit.line,
                        "id": edit.track_id.get(),
                        "error": error,
                    })),
                }
            }
        }
    }

    let incomplete = !refused.is_empty() || !failed.is_empty() || stopped.is_some();
    let mut output = json!({
        "dry_run": dry_run,
        "lines": lines.len(),
        "already_applied": already_applied,
        "refused": refused,
        "failed": failed,
    });
    if dry_run {
        output["to_apply"] = json!(done);
        output["changes"] = Json::Array(planned);
    } else {
        output["applied"] = json!(done);
    }
    let mut ran = Ran::new(output, incomplete, retagged);
    if let Some(stopped) = stopped {
        ran.output["stopped"] = stopped;
        ran.status = ExitStatus::Failure;
    }
    Ok(ran)
}

fn apply(
    runtime: &mut ApplicationRuntime,
    commands: Vec<ApplicationCommand>,
) -> Result<(), String> {
    for command in commands {
        runtime
            .handle_command(command)
            .map_err(|error| error_name(&error))?;
    }
    Ok(())
}

fn refusal_json(edit: &EditLine, refusal: &Refusal) -> Json {
    let (reason, detail) = match refusal {
        Refusal::Changed(conflicts) => (
            "changed_since_read",
            json!(
                conflicts
                    .iter()
                    .map(|conflict| json!({
                        "field": conflict.field.name(),
                        "expected": conflict.expected.to_json(),
                        "current": conflict.current.to_json(),
                    }))
                    .collect::<Vec<_>>()
            ),
        ),
        Refusal::FileMissing(fields) => (
            "file_missing",
            json!(fields.iter().map(|field| field.name()).collect::<Vec<_>>()),
        ),
        Refusal::EmptyPlaybackRange { start, stop } => (
            "empty_playback_range",
            json!({ "start_ms": start.to_json(), "stop_ms": stop.to_json() }),
        ),
    };
    json!({
        "line": edit.line,
        "id": edit.track_id.get(),
        "reason": reason,
        "fields": detail,
    })
}

#[cfg(test)]
#[allow(clippy::panic, reason = "test failures use panic! to report context")]
mod tests {
    use sustain_app_runtime::{
        PlayStatistics, Rating, TrackLocation, TrackMetadata, TrackRelativePath,
    };

    use super::*;

    fn track() -> Track {
        Track {
            id: TrackId::new(1).expect("an id"),
            location: TrackLocation::available(
                TrackRelativePath::new("a.flac").expect("a relative path"),
            ),
            metadata: TrackMetadata {
                title: Some("X - Dub Mix".to_owned()),
                genre: Some("House".to_owned()),
                ..TrackMetadata::default()
            },
            rating: Rating::unrated(),
            checked: true,
            statistics: PlayStatistics::default(),
            file_size_bytes: None,
            has_embedded_artwork: None,
            file_modified_at: None,
        }
    }

    fn one_line(line: &str) -> EditLine {
        let mut lines = parse(line).unwrap_or_else(|problems| panic!("{problems:?}"));
        assert_eq!(lines.len(), 1);
        lines.remove(0)
    }

    fn problems(input: &str) -> Vec<String> {
        match parse(input) {
            Ok(lines) => panic!("{input} parsed: {lines:?}"),
            Err(problems) => problems
                .into_iter()
                .map(|problem| problem.message)
                .collect(),
        }
    }

    #[test]
    fn expect_names_exactly_the_fields_set_changes() {
        assert_eq!(
            problems(r#"{"id":1,"expect":{},"set":{"title":"X"}}"#),
            ["'expect' does not say what 'title' holds now"]
        );
        assert_eq!(
            problems(r#"{"id":1,"expect":{"title":"X","genre":null},"set":{"title":"Y"}}"#),
            ["'expect' names 'genre', which 'set' does not change"]
        );
        assert_eq!(
            problems(r#"{"id":1,"expect":{},"set":{}}"#),
            ["'set' changes no field"]
        );
    }

    #[test]
    fn a_track_is_changed_by_one_line_and_every_problem_is_told() {
        let input = [
            r#"{"id":1,"expect":{"title":"A"},"set":{"title":"B"}}"#,
            r#"{"id":1,"expect":{"genre":null},"set":{"genre":"C"}}"#,
            r#"{"id":2,"expect":{"relative_path":"a"},"set":{"relative_path":"b"}}"#,
            "not json",
        ]
        .join("\n");
        let problems = problems(&input);
        assert_eq!(problems.len(), 3, "{problems:?}");
        assert!(problems[0].contains("as line 1 does: one line per track"));
        assert!(problems[1].starts_with("'relative_path' is not a field an agent can change"));
    }

    #[test]
    fn each_field_is_judged_alone_so_a_line_cut_short_is_finished() {
        let mut track = track();
        // The genre was changed by an earlier run of the same line; the
        // title was not.
        track.metadata.genre = Some("Deep House".to_owned());
        let edit = one_line(
            r#"{"id":1,"expect":{"title":"X - Dub Mix","genre":"House"},"set":{"title":"X (Dub Mix)","genre":"Deep House"}}"#,
        );

        match judge(&edit, &track, &TrackPlaybackOptions::default()) {
            Verdict::Apply { changes, commands } => {
                assert_eq!(
                    changes,
                    [Change {
                        field: Field::Title,
                        before: Value::Text("X - Dub Mix".to_owned()),
                        after: Value::Text("X (Dub Mix)".to_owned()),
                    }]
                );
                assert_eq!(commands.len(), 1);
            }
            other => panic!("{other:?}"),
        }

        track.metadata.title = Some("X (Dub Mix)".to_owned());
        assert!(matches!(
            judge(&edit, &track, &TrackPlaybackOptions::default()),
            Verdict::AlreadyApplied
        ));
    }

    #[test]
    fn a_sort_name_already_as_asked_stays_when_its_name_changes() {
        let edit = one_line(
            r#"{"id":1,"expect":{"artist":null,"artist_sort":null},"set":{"artist":"The Beatles","artist_sort":null}}"#,
        );

        let Verdict::Apply { changes, commands } =
            judge(&edit, &track(), &TrackPlaybackOptions::default())
        else {
            panic!("the line applies");
        };
        assert_eq!(
            changes
                .iter()
                .map(|change| change.field)
                .collect::<Vec<_>>(),
            [Field::Artist]
        );
        let [ApplicationCommand::UpdateMetadata { change, .. }] = commands.as_slice() else {
            panic!("{commands:?}");
        };
        let mut metadata = track().metadata;
        metadata.apply_change(change);
        assert_eq!(metadata.artist.as_deref(), Some("The Beatles"));
        assert_eq!(
            metadata.artist_sort, None,
            "not the generated 'Beatles (The)'"
        );
    }

    #[test]
    fn a_field_that_holds_neither_value_refuses_the_whole_line() {
        let edit = one_line(
            r#"{"id":1,"expect":{"title":"X - Dub Mix","genre":"Techno"},"set":{"title":"X (Dub Mix)","genre":"Deep House"}}"#,
        );

        match judge(&edit, &track(), &TrackPlaybackOptions::default()) {
            Verdict::Refused(Refusal::Changed(conflicts)) => assert_eq!(
                conflicts,
                [Conflict {
                    field: Field::Genre,
                    expected: Value::Text("Techno".to_owned()),
                    current: Value::Text("House".to_owned()),
                }]
            ),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_missing_file_refuses_only_the_fields_written_to_its_tags() {
        let mut track = track();
        track.location = TrackLocation::missing(track.location.relative_path);
        let tags = one_line(r#"{"id":1,"expect":{"genre":"House"},"set":{"genre":"Techno"}}"#);
        let statistics = one_line(r#"{"id":1,"expect":{"play_count":0},"set":{"play_count":3}}"#);

        assert!(matches!(
            judge(&tags, &track, &TrackPlaybackOptions::default()),
            Verdict::Refused(Refusal::FileMissing(fields)) if fields == [Field::Genre]
        ));
        assert!(matches!(
            judge(&statistics, &track, &TrackPlaybackOptions::default()),
            Verdict::Apply { .. }
        ));
    }

    #[test]
    fn the_metadata_change_that_may_move_the_file_comes_last() {
        let edit = one_line(
            r#"{"id":1,"expect":{"title":"X - Dub Mix","rating":0,"play_count":0,"skip_when_shuffling":0},"set":{"title":"X (Dub Mix)","rating":5,"play_count":9,"skip_when_shuffling":1}}"#,
        );

        let Verdict::Apply { commands, .. } =
            judge(&edit, &track(), &TrackPlaybackOptions::default())
        else {
            panic!("the line applies");
        };
        let kinds: Vec<&str> = commands
            .iter()
            .map(|command| match command {
                ApplicationCommand::ChangeTrackPlaybackOptions { .. } => "playback",
                ApplicationCommand::SetPlayStatistics { .. } => "statistics",
                ApplicationCommand::SetRating { .. } => "rating",
                ApplicationCommand::UpdateMetadata { .. } => "metadata",
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(kinds, ["playback", "statistics", "rating", "metadata"]);
    }

    #[test]
    fn a_start_after_the_stop_is_refused() {
        let edit = one_line(
            r#"{"id":1,"expect":{"start_ms":null,"stop_ms":null},"set":{"start_ms":9000,"stop_ms":4000}}"#,
        );

        assert!(matches!(
            judge(&edit, &track(), &TrackPlaybackOptions::default()),
            Verdict::Refused(Refusal::EmptyPlaybackRange { .. })
        ));
    }
}
