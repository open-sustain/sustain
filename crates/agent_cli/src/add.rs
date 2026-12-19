// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! `sustain agent add`: add files to the library, as Add to Library does.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::{Value as Json, json};
use sustain_app_runtime::{ApplicationRuntime, run_library_import_task};

use crate::input::{self, Object};
use crate::report::{ExitStatus, InputProblem, Ran, Report, error_name};

/// One line of input: a file or a folder to add.
#[derive(Debug)]
pub(crate) struct AddLine {
    pub(crate) line: usize,
    pub(crate) path: PathBuf,
}

/// The lines of `input`, or every problem found in them.
pub(crate) fn parse(input: &str) -> Result<Vec<AddLine>, Vec<InputProblem>> {
    let mut lines = Vec::new();
    let mut problems = Vec::new();
    let mut line_of_path = BTreeMap::new();
    for (line, object) in input::objects(input) {
        let added = match object.and_then(|object| add_line(line, &object)) {
            Ok(added) => added,
            Err(problem) => {
                problems.push(problem);
                continue;
            }
        };
        if let Some(first) = line_of_path.insert(added.path.clone(), line) {
            problems.push(InputProblem::at(
                line,
                format!("adds the path that line {first} adds"),
            ));
            continue;
        }
        lines.push(added);
    }
    if lines.is_empty() && problems.is_empty() {
        problems.push(InputProblem {
            line: None,
            message: "the input holds no path".to_owned(),
        });
    }
    if problems.is_empty() {
        Ok(lines)
    } else {
        Err(problems)
    }
}

fn add_line(line: usize, object: &Object) -> Result<AddLine, InputProblem> {
    input::only_keys(line, object, &["path"])?;
    let path = object
        .get("path")
        .and_then(Json::as_str)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .ok_or_else(|| {
            InputProblem::at(
                line,
                "'path' must be the absolute path of a file or a folder",
            )
        })?;
    Ok(AddLine { line, path })
}

pub(crate) fn run(
    lines: Vec<AddLine>,
    runtime: &mut ApplicationRuntime,
    dry_run: bool,
) -> Result<Ran, Report> {
    let problems: Vec<InputProblem> = lines
        .iter()
        .filter(|added| !added.path.exists())
        .map(|added| {
            InputProblem::at(
                added.line,
                format!("nothing is at {}", added.path.display()),
            )
        })
        .collect();
    if !problems.is_empty() {
        return Err(Report::invalid_input(&problems));
    }
    let paths: Vec<PathBuf> = lines.into_iter().map(|added| added.path).collect();
    if dry_run {
        plan(paths, runtime)
    } else {
        add(paths, runtime)
    }
}

/// The audio files adding `paths` would consider.
fn plan(paths: Vec<PathBuf>, runtime: &ApplicationRuntime) -> Result<Ran, Report> {
    let files = runtime
        .library_import_files(paths)
        .map_err(|error| could_not_add(&error_name(&error)))?;
    let found: Vec<String> = files.files.iter().map(|path| display(path)).collect();
    let unreadable: Vec<String> = files.unreadable.iter().map(|path| display(path)).collect();
    let incomplete = !unreadable.is_empty();
    Ok(Ran::new(
        json!({
            "dry_run": true,
            "found": found,
            "unreadable": unreadable,
            "note": "Adding skips the files the library already holds and, in a library that references its files, those outside its folder.",
        }),
        incomplete,
        BTreeSet::new(),
    ))
}

/// Add `paths` to the library, as the window's import does, before
/// returning.
fn add(paths: Vec<PathBuf>, runtime: &mut ApplicationRuntime) -> Result<Ran, Report> {
    let task = runtime
        .prepare_library_import(paths)
        .map_err(|error| could_not_add(&error_name(&error)))?;
    let result = match run_library_import_task(task) {
        Ok(result) => result,
        Err(error) => {
            let name = error_name(&error);
            runtime.fail_library_import(error);
            return Err(could_not_add(&name));
        }
    };
    let added_ids: Vec<_> = result.tracks.iter().map(|track| track.id).collect();
    let summary = result.summary.clone();
    let failed: Vec<Json> = result
        .failures
        .iter()
        .map(|failure| {
            json!({
                "path": display(&failure.path),
                "reason": format!("{:?}", failure.reason),
            })
        })
        .collect();
    runtime.apply_library_import_result(result);
    let added: Vec<Json> = added_ids
        .iter()
        .filter_map(|&id| runtime.library_track(id))
        .map(|track| {
            json!({
                "id": track.id.get(),
                "relative_path": track.location.relative_path.as_path().display().to_string(),
                "title": track.metadata.title,
                "artist": track.metadata.artist,
                "album": track.metadata.album,
                "duration_ms": track
                    .metadata
                    .duration
                    .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)),
            })
        })
        .collect();
    let incomplete = !failed.is_empty() || summary.stopped_on_error;
    Ok(Ran::new(
        json!({
            "dry_run": false,
            "added": added,
            "already_in_library": summary.duplicate_files,
            "failed": failed,
            "stopped_on_error": summary.stopped_on_error,
        }),
        incomplete,
        BTreeSet::new(),
    ))
}

fn could_not_add(error: &str) -> Report {
    Report::error(
        ExitStatus::Failure,
        "add_failed",
        format!("The files could not be added ({error}); nothing was added."),
    )
}

fn display(path: &Path) -> String {
    path.display().to_string()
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
    fn a_line_names_a_file_or_a_folder_once() {
        let lines = parse("{\"path\":\"/downloads/Album\"}\n{\"path\":\"/downloads/x.flac\"}")
            .expect("parsed");
        let paths: Vec<_> = lines.iter().map(|added| added.path.clone()).collect();
        assert_eq!(
            paths,
            vec![
                PathBuf::from("/downloads/Album"),
                PathBuf::from("/downloads/x.flac")
            ]
        );
        assert_eq!(
            problems("{\"path\":\"/a\"}\n{\"path\":\"/a\"}"),
            vec!["adds the path that line 1 adds".to_owned()]
        );
        assert!(problems("{\"path\":\"a.flac\"}")[0].starts_with("'path' must be the absolute"));
        assert!(problems("{\"paths\":[\"/a\"]}")[0].starts_with("has an unknown key 'paths'"));
        assert_eq!(problems(""), vec!["the input holds no path".to_owned()]);
    }
}
