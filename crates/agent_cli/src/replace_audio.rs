// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! `sustain agent replace-audio`: replace a track's audio with another
//! file, keeping the track.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value as Json, json};
use sustain_app_runtime::{
    ApplicationCommand, ApplicationRuntime, ApplicationRuntimeError, CommandOutcome,
    TrackAudioProperties, TrackId,
};

use crate::input::{self, Object};
use crate::report::{InputProblem, Ran, Report, error_name};

/// One line of input: the track, the file whose audio replaces its own,
/// and the place the agent read for the track.
#[derive(Debug)]
pub(crate) struct ReplaceAudioLine {
    pub(crate) line: usize,
    pub(crate) track_id: TrackId,
    pub(crate) audio: PathBuf,
    pub(crate) expected_relative_path: String,
}

/// The lines of `input`, or every problem found in them.
pub(crate) fn parse(input: &str) -> Result<Vec<ReplaceAudioLine>, Vec<InputProblem>> {
    let mut lines = Vec::new();
    let mut problems = Vec::new();
    let mut line_of_track = BTreeMap::new();
    let mut line_of_audio = BTreeMap::new();
    for (line, object) in input::objects(input) {
        let replacement = match object.and_then(|object| replace_audio_line(line, &object)) {
            Ok(replacement) => replacement,
            Err(problem) => {
                problems.push(problem);
                continue;
            }
        };
        if let Some(first) = line_of_track.insert(replacement.track_id, line) {
            problems.push(InputProblem::at(
                line,
                format!(
                    "replaces the audio of track {} again, as line {first} does",
                    replacement.track_id.get()
                ),
            ));
            continue;
        }
        if let Some(first) = line_of_audio.insert(replacement.audio.clone(), line) {
            problems.push(InputProblem::at(
                line,
                format!("uses the file that line {first} uses"),
            ));
            continue;
        }
        lines.push(replacement);
    }
    if lines.is_empty() && problems.is_empty() {
        problems.push(InputProblem {
            line: None,
            message: "the input holds no replacement".to_owned(),
        });
    }
    if problems.is_empty() {
        Ok(lines)
    } else {
        Err(problems)
    }
}

fn replace_audio_line(line: usize, object: &Object) -> Result<ReplaceAudioLine, InputProblem> {
    input::only_keys(line, object, &["id", "audio", "expect"])?;
    let track_id = input::track_id(
        line,
        "id",
        object
            .get("id")
            .ok_or_else(|| InputProblem::at(line, "has no 'id'"))?,
    )?;
    let audio = object
        .get("audio")
        .and_then(Json::as_str)
        .map(PathBuf::from)
        .filter(|audio| audio.is_absolute())
        .ok_or_else(|| InputProblem::at(line, "'audio' must be the absolute path of a file"))?;
    let expected_relative_path = match object.get("expect") {
        Some(Json::Object(expect)) if expect.len() == 1 => expect
            .get("relative_path")
            .and_then(Json::as_str)
            .map(str::to_owned),
        _ => None,
    }
    .ok_or_else(|| {
        InputProblem::at(
            line,
            "'expect' must be {\"relative_path\": the track's relative_path as you read it}",
        )
    })?;
    Ok(ReplaceAudioLine {
        line,
        track_id,
        audio,
        expected_relative_path,
    })
}

pub(crate) fn run(
    lines: Vec<ReplaceAudioLine>,
    runtime: &mut ApplicationRuntime,
    dry_run: bool,
) -> Result<Ran, Report> {
    let problems: Vec<InputProblem> = lines
        .iter()
        .filter(|replacement| runtime.library_track(replacement.track_id).is_none())
        .map(|replacement| {
            InputProblem::at(
                replacement.line,
                format!("no track has id {}", replacement.track_id.get()),
            )
        })
        .collect();
    if !problems.is_empty() {
        return Err(Report::invalid_input(&problems));
    }

    let library_root = runtime
        .settings()
        .library
        .path
        .as_deref()
        .and_then(|path| fs::canonicalize(path).ok());
    let mut planned = Vec::new();
    let mut replaced = Vec::new();
    let mut refused = Vec::new();
    let mut failed = Vec::new();
    let mut originals_kept = false;
    for replacement in lines {
        let checked = match check(&replacement, runtime, library_root.as_deref()) {
            Ok(checked) => checked,
            Err(refusal) => {
                refused.push(refusal);
                continue;
            }
        };
        if dry_run {
            planned.push(checked);
            continue;
        }
        let command = ApplicationCommand::ReplaceTrackAudio {
            track_id: replacement.track_id,
            audio: replacement.audio.clone(),
        };
        match runtime.handle_command(command) {
            Ok(CommandOutcome::AudioReplaced { original_retained }) => {
                originals_kept |= original_retained;
                let relative_path = runtime
                    .library_track(replacement.track_id)
                    .map(|track| track.location.relative_path.as_path().display().to_string());
                replaced.push(json!({
                    "line": replacement.line,
                    "id": replacement.track_id.get(),
                    "relative_path": relative_path,
                    "original": if original_retained {
                        json!({
                            "relative_path": replacement.expected_relative_path,
                            "trashed": false,
                            "note": "The original file could not go to the trash: it is still in the library folder, no longer part of the library.",
                        })
                    } else {
                        json!({ "relative_path": replacement.expected_relative_path, "trashed": true })
                    },
                }));
            }
            Ok(_) => failed.push(json!({
                "line": replacement.line,
                "error": "the replacement did not finish before the command returned",
            })),
            Err(error) => failed.push(json!({
                "line": replacement.line,
                "error": error_name(&error),
            })),
        }
    }
    let incomplete = !refused.is_empty() || !failed.is_empty() || originals_kept;
    let mut output = json!({
        "dry_run": dry_run,
        "refused": refused,
        "failed": failed,
    });
    if dry_run {
        output["to_replace"] = Json::Array(planned);
    } else {
        output["replaced"] = Json::Array(replaced);
    }
    Ok(Ran::new(output, incomplete, BTreeSet::new()))
}

/// What replacing the audio of `replacement`'s track would be, or why it
/// is refused. `library_root` is the library folder by its real path.
fn check(
    replacement: &ReplaceAudioLine,
    runtime: &ApplicationRuntime,
    library_root: Option<&Path>,
) -> Result<Json, Json> {
    let refusal = |reason: &str, detail: Json| {
        json!({
            "line": replacement.line,
            "id": replacement.track_id.get(),
            "reason": reason,
            "detail": detail,
        })
    };
    let Some(track) = runtime.library_track(replacement.track_id) else {
        return Err(refusal("no_track", Json::Null));
    };
    if track.location.is_missing() {
        return Err(refusal("file_missing", Json::Null));
    }
    let relative_path = track.location.relative_path.as_path();
    if relative_path.to_str() != Some(replacement.expected_relative_path.as_str()) {
        return Err(refusal(
            "track_changed",
            json!({ "relative_path": relative_path.display().to_string() }),
        ));
    }
    if !replacement.audio.is_file() {
        return Err(refusal(
            "audio_not_found",
            json!({ "audio": replacement.audio.display().to_string() }),
        ));
    }
    // A track's own file would change under any later line that reads it,
    // and two tracks holding one recording are duplicates to merge.
    if let Some(owner) =
        library_root.and_then(|root| track_with_file(runtime, root, &replacement.audio))
    {
        return Err(refusal(
            "audio_is_a_track",
            json!({
                "track": owner.get(),
                "note": "This file is the audio of a track in the library: merge the two tracks instead.",
            }),
        ));
    }
    let current = audio_json(relative_path, &track.metadata.audio_properties());
    let new = match runtime.check_track_audio_replacement(replacement.track_id, &replacement.audio)
    {
        Ok(properties) => properties,
        Err(ApplicationRuntimeError::AudioReplacementFailed) => {
            return Err(refusal(
                "not_audio",
                json!({
                    "audio": replacement.audio.display().to_string(),
                    "note": "Sustain does not read this file as audio with a length.",
                }),
            ));
        }
        Err(error) => return Err(refusal(&error_name(&error), Json::Null)),
    };
    let duration_difference_ms = track
        .metadata
        .duration
        .zip(new.duration)
        .map(|(current, new)| duration_ms(new) - duration_ms(current));
    Ok(json!({
        "line": replacement.line,
        "id": replacement.track_id.get(),
        "relative_path": replacement.expected_relative_path,
        "current": current,
        "replacement": audio_json(&replacement.audio, &new),
        "duration_difference_ms": duration_difference_ms,
    }))
}

/// The track whose file is at `path`, in the library folder `root`.
fn track_with_file(runtime: &ApplicationRuntime, root: &Path, path: &Path) -> Option<TrackId> {
    let path = fs::canonicalize(path).ok()?;
    let relative_path = path.strip_prefix(root).ok()?;
    runtime
        .library_tracks()
        .iter()
        .find(|track| track.location.relative_path.as_path() == relative_path)
        .map(|track| track.id)
}

fn audio_json(path: &Path, properties: &TrackAudioProperties) -> Json {
    json!({
        "format": path.extension().and_then(|extension| extension.to_str()).map(str::to_lowercase),
        "duration_ms": properties.duration.map(duration_ms),
        "bitrate_kbps": properties.bitrate_kbps,
        "sample_rate_hz": properties.sample_rate_hz,
        "bit_depth": properties.bit_depth,
        "channels": properties.channels,
    })
}

fn duration_ms(duration: std::time::Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

#[cfg(test)]
#[allow(clippy::panic, reason = "test failures use panic! to report context")]
mod tests {
    use super::*;

    fn problems(input: &str) -> Vec<String> {
        match parse(input) {
            Ok(lines) => panic!("{input} parsed as {lines:?}"),
            Err(problems) => problems
                .into_iter()
                .map(|problem| problem.message)
                .collect(),
        }
    }

    #[test]
    fn a_line_names_the_track_the_file_and_the_path_read() {
        let lines =
            parse(r#"{"id":7,"audio":"/staged/7.flac","expect":{"relative_path":"A/B/01 X.mp3"}}"#)
                .expect("parsed");
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].track_id.get(), 7);
        assert_eq!(lines[0].audio, PathBuf::from("/staged/7.flac"));
        assert_eq!(lines[0].expected_relative_path, "A/B/01 X.mp3");
    }

    #[test]
    fn a_line_without_what_was_read_or_with_a_relative_file_is_refused() {
        assert!(
            problems(r#"{"id":7,"audio":"/staged/7.flac"}"#)[0].starts_with("'expect' must be")
        );
        assert!(
            problems(r#"{"id":7,"audio":"/a.flac","expect":{"relative_path":"x","title":"y"}}"#)[0]
                .starts_with("'expect' must be")
        );
        assert!(
            problems(r#"{"id":7,"audio":"7.flac","expect":{"relative_path":"x"}}"#)[0]
                .starts_with("'audio' must be the absolute path")
        );
        assert!(
            problems(r#"{"id":7,"audio":"/a.flac","expect":{"relative_path":"x"},"tracks":[1]}"#)
                [0]
            .starts_with("has an unknown key 'tracks'")
        );
    }

    #[test]
    fn a_track_or_a_file_used_twice_is_refused() {
        let input = [
            r#"{"id":7,"audio":"/a.flac","expect":{"relative_path":"x"}}"#,
            r#"{"id":7,"audio":"/b.flac","expect":{"relative_path":"x"}}"#,
            r#"{"id":8,"audio":"/a.flac","expect":{"relative_path":"y"}}"#,
        ]
        .join("\n");
        assert_eq!(
            problems(&input),
            vec![
                "replaces the audio of track 7 again, as line 1 does".to_owned(),
                "uses the file that line 1 uses".to_owned(),
            ]
        );
        assert_eq!(
            problems("\n"),
            vec!["the input holds no replacement".to_owned()]
        );
    }
}
