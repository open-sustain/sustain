// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! `sustain agent merge`: merge duplicate tracks into one, as the merge
//! dialog does.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value as Json, json};
use sustain_app_runtime::{
    ApplicationCommand, ApplicationRuntime, DuplicateConsolidationRequest, DuplicateMetadataField,
    DuplicateMetadataFieldSelection, Track, TrackId, TrackPlaybackOptions,
    default_duplicate_merge_choices, plan_duplicate_consolidation,
};

use crate::fields::{Field, Table};
use crate::input::{self, Object};
use crate::report::{InputProblem, Ran, Report, error_name};

/// One line of input: the tracks to merge and the choices made for them.
#[derive(Debug)]
pub(crate) struct MergeLine {
    pub(crate) line: usize,
    pub(crate) track_ids: Vec<TrackId>,
    pub(crate) audio: Option<TrackId>,
    pub(crate) artwork: Option<TrackId>,
    pub(crate) rating: Option<TrackId>,
    pub(crate) metadata: Vec<DuplicateMetadataFieldSelection>,
}

/// The lines of `input`, or every problem found in them.
pub(crate) fn parse(input: &str) -> Result<Vec<MergeLine>, Vec<InputProblem>> {
    let mut lines = Vec::new();
    let mut problems = Vec::new();
    let mut line_of_track = BTreeMap::new();
    for (line, object) in input::objects(input) {
        let merge = match object.and_then(|object| merge_line(line, &object)) {
            Ok(merge) => merge,
            Err(problem) => {
                problems.push(problem);
                continue;
            }
        };
        let repeated = merge
            .track_ids
            .iter()
            .find_map(|id| line_of_track.get(id).map(|first| (*id, *first)));
        match repeated {
            Some((id, first)) => problems.push(InputProblem::at(
                line,
                format!("merges track {} again, as line {first} does", id.get()),
            )),
            None => {
                line_of_track.extend(merge.track_ids.iter().map(|id| (*id, line)));
                lines.push(merge);
            }
        }
    }
    if lines.is_empty() && problems.is_empty() {
        problems.push(InputProblem {
            line: None,
            message: "the input holds no merge".to_owned(),
        });
    }
    if problems.is_empty() {
        Ok(lines)
    } else {
        Err(problems)
    }
}

fn merge_line(line: usize, object: &Object) -> Result<MergeLine, InputProblem> {
    input::only_keys(
        line,
        object,
        &["tracks", "audio", "artwork", "rating", "metadata"],
    )?;
    let track_ids = input::track_ids(
        line,
        "tracks",
        object
            .get("tracks")
            .ok_or_else(|| InputProblem::at(line, "has no 'tracks'"))?,
    )?;
    if track_ids.len() < 2 {
        return Err(InputProblem::at(
            line,
            "'tracks' must name two tracks or more",
        ));
    }
    let choice = |key: &str| -> Result<Option<TrackId>, InputProblem> {
        object
            .get(key)
            .map(|json| chosen_track(line, key, json, &track_ids))
            .transpose()
    };
    let metadata = match object.get("metadata") {
        None => Vec::new(),
        Some(Json::Object(choices)) => metadata_choices(line, choices, &track_ids)?,
        Some(_) => {
            return Err(InputProblem::at(
                line,
                "'metadata' must be an object of fields, each naming the track to take it from",
            ));
        }
    };
    Ok(MergeLine {
        line,
        audio: choice("audio")?,
        artwork: choice("artwork")?,
        rating: choice("rating")?,
        metadata,
        track_ids,
    })
}

fn chosen_track(
    line: usize,
    key: &str,
    json: &Json,
    track_ids: &[TrackId],
) -> Result<TrackId, InputProblem> {
    let id = input::track_id(line, key, json)?;
    if track_ids.contains(&id) {
        Ok(id)
    } else {
        Err(InputProblem::at(
            line,
            format!("'{key}' names track {}, which 'tracks' does not", id.get()),
        ))
    }
}

fn metadata_choices(
    line: usize,
    choices: &Map<String, Json>,
    track_ids: &[TrackId],
) -> Result<Vec<DuplicateMetadataFieldSelection>, InputProblem> {
    choices
        .iter()
        .map(|(name, json)| {
            let field = Field::named(name).and_then(merged_field).ok_or_else(|| {
                InputProblem::at(
                    line,
                    format!(
                        "'{name}' is not a field a merge chooses; `sustain agent schema` lists them"
                    ),
                )
            })?;
            Ok(DuplicateMetadataFieldSelection {
                field,
                track_id: chosen_track(line, &format!("metadata.{name}"), json, track_ids)?,
            })
        })
        .collect()
}

/// The merge's choice for `field`, when a merge chooses it.
pub(crate) fn merged_field(field: Field) -> Option<DuplicateMetadataField> {
    Some(match field {
        Field::Title => DuplicateMetadataField::Title,
        Field::Artist => DuplicateMetadataField::Artist,
        Field::Album => DuplicateMetadataField::Album,
        Field::AlbumArtist => DuplicateMetadataField::AlbumArtist,
        Field::Composer => DuplicateMetadataField::Composer,
        Field::Grouping => DuplicateMetadataField::Grouping,
        Field::Genre => DuplicateMetadataField::Genre,
        Field::TrackNumber => DuplicateMetadataField::TrackNumber,
        Field::TrackTotal => DuplicateMetadataField::TrackTotal,
        Field::DiscNumber => DuplicateMetadataField::DiscNumber,
        Field::DiscTotal => DuplicateMetadataField::DiscTotal,
        Field::Year => DuplicateMetadataField::Year,
        Field::Compilation => DuplicateMetadataField::Compilation,
        Field::BpmHundredths => DuplicateMetadataField::Bpm,
        Field::MusicalKey => DuplicateMetadataField::Key,
        Field::Comments => DuplicateMetadataField::Comments,
        Field::Lyrics => DuplicateMetadataField::Lyrics,
        _ => return None,
    })
}

pub(crate) fn run(
    lines: Vec<MergeLine>,
    runtime: &mut ApplicationRuntime,
    dry_run: bool,
) -> Result<Ran, Report> {
    let mut problems = Vec::new();
    let mut merges = Vec::new();
    for merge in lines {
        let mut tracks = Vec::new();
        for id in &merge.track_ids {
            match runtime.library_track(*id) {
                Some(track) => tracks.push(track.clone()),
                None => problems.push(InputProblem::at(
                    merge.line,
                    format!("no track has id {}", id.get()),
                )),
            }
        }
        if tracks.len() == merge.track_ids.len() {
            merges.push((merge, tracks));
        }
    }
    if !problems.is_empty() {
        return Err(Report::invalid_input(&problems));
    }

    let mut planned = Vec::new();
    let mut merged = Vec::new();
    let mut refused = Vec::new();
    let mut failed = Vec::new();
    let mut retagged = BTreeSet::new();
    for (merge, tracks) in merges {
        let missing: Vec<i64> = tracks
            .iter()
            .filter(|track| track.location.is_missing())
            .map(|track| track.id.get())
            .collect();
        if !missing.is_empty() {
            refused.push(json!({
                "line": merge.line,
                "reason": "file_missing",
                "tracks": missing,
            }));
            continue;
        }
        let Some(request) = request(&merge, &tracks, runtime) else {
            refused.push(json!({ "line": merge.line, "reason": "no_choices" }));
            continue;
        };
        let kept = request.audio_track_id;
        let removed: Vec<i64> = request
            .track_ids
            .iter()
            .filter(|id| **id != kept)
            .map(|id| id.get())
            .collect();
        if dry_run {
            match preview(&request, &tracks, runtime) {
                Ok(result) => planned.push(json!({
                    "line": merge.line,
                    "kept": kept.get(),
                    "removed": removed,
                    "choices": choices_json(&request),
                    "result": result,
                })),
                Err(reason) => refused.push(json!({ "line": merge.line, "reason": reason })),
            }
            continue;
        }
        let choices = choices_json(&request);
        match runtime.handle_command(ApplicationCommand::ConsolidateDuplicateTracks(request)) {
            Ok(_) => {
                retagged.insert(kept);
                merged.push(json!({
                    "line": merge.line,
                    "kept": kept.get(),
                    "removed": removed,
                    "choices": choices,
                }));
            }
            Err(error) => failed.push(json!({ "line": merge.line, "error": error_name(&error) })),
        }
    }
    let incomplete = !refused.is_empty() || !failed.is_empty();
    let mut output = json!({
        "dry_run": dry_run,
        "refused": refused,
        "failed": failed,
    });
    if dry_run {
        output["to_merge"] = Json::Array(planned);
    } else {
        output["merged"] = Json::Array(merged);
    }
    Ok(Ran::new(output, incomplete, retagged))
}

/// The merge `merge` asks for, each choice it leaves out made as the merge
/// dialog makes it.
fn request(
    merge: &MergeLine,
    tracks: &[Track],
    runtime: &ApplicationRuntime,
) -> Option<DuplicateConsolidationRequest> {
    let defaults = default_duplicate_merge_choices(tracks)?;
    let audio_track_id = merge.audio.unwrap_or(defaults.audio_track_id);
    let mut metadata = defaults.metadata;
    for chosen in &merge.metadata {
        for selection in &mut metadata.fields {
            if selection.field == chosen.field {
                selection.track_id = chosen.track_id;
            }
        }
    }
    let artwork_track_id = merge
        .artwork
        .or_else(|| runtime.duplicate_merge_artwork_track_id(tracks))
        .unwrap_or(audio_track_id);
    Some(DuplicateConsolidationRequest {
        track_ids: merge.track_ids.clone(),
        audio_track_id,
        metadata,
        artwork_track_id,
        rating_track_id: merge.rating.unwrap_or(defaults.rating_track_id),
    })
}

/// What the kept track would hold, field by field.
fn preview(
    request: &DuplicateConsolidationRequest,
    tracks: &[Track],
    runtime: &ApplicationRuntime,
) -> Result<Json, String> {
    let held = |id: TrackId| tracks.iter().find(|track| track.id == id);
    let file_size = held(request.audio_track_id)
        .and_then(|track| track.file_size_bytes)
        .unwrap_or(0);
    let has_artwork = held(request.artwork_track_id)
        .and_then(|track| track.has_embedded_artwork)
        .unwrap_or(false);
    let plan =
        plan_duplicate_consolidation(tracks, runtime.playlists(), request, file_size, has_artwork)
            .map_err(|error| format!("{error:?}"))?;
    let options = TrackPlaybackOptions::default();
    let fields: Map<String, Json> = Field::ALL
        .into_iter()
        .filter(|field| field.table() == Table::Tracks)
        .map(|field| {
            (
                field.name().to_owned(),
                field.current(&plan.survivor, &options).to_json(),
            )
        })
        .collect();
    Ok(Json::Object(fields))
}

fn choices_json(request: &DuplicateConsolidationRequest) -> Json {
    let metadata: Map<String, Json> = Field::ALL
        .into_iter()
        .filter_map(|field| {
            let merged = merged_field(field)?;
            let selection = request
                .metadata
                .fields
                .iter()
                .find(|selection| selection.field == merged)?;
            Some((field.name().to_owned(), json!(selection.track_id.get())))
        })
        .collect();
    json!({
        "audio": request.audio_track_id.get(),
        "artwork": request.artwork_track_id.get(),
        "rating": request.rating_track_id.get(),
        "metadata": metadata,
    })
}

#[cfg(test)]
#[allow(clippy::panic, reason = "test failures use panic! to report context")]
mod tests {
    use super::*;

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
    fn a_merge_names_its_tracks_and_its_choices_among_them() {
        let lines =
            parse(r#"{"tracks":[4,7],"audio":7,"metadata":{"title":4,"bpm_hundredths":7}}"#)
                .unwrap_or_else(|problems| panic!("{problems:?}"));
        let merge = &lines[0];
        assert_eq!(merge.audio.map(TrackId::get), Some(7));
        assert_eq!(merge.artwork, None);
        assert_eq!(
            merge
                .metadata
                .iter()
                .map(|selection| (selection.field, selection.track_id.get()))
                .collect::<Vec<_>>(),
            [
                (DuplicateMetadataField::Bpm, 7),
                (DuplicateMetadataField::Title, 4),
            ]
        );
    }

    #[test]
    fn a_merge_that_cannot_be_made_is_refused() {
        assert_eq!(
            problems(r#"{"tracks":[4]}"#),
            ["'tracks' must name two tracks or more"]
        );
        assert_eq!(
            problems(r#"{"tracks":[4,7],"rating":9}"#),
            ["'rating' names track 9, which 'tracks' does not"]
        );
        assert!(
            problems(r#"{"tracks":[4,7],"metadata":{"play_count":4}}"#)[0]
                .starts_with("'play_count' is not a field a merge chooses")
        );
        assert_eq!(
            problems("{\"tracks\":[4,7]}\n{\"tracks\":[8,7]}"),
            ["merges track 7 again, as line 1 does"]
        );
    }
}
