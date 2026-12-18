// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! `sustain agent playlist`: create folders and playlists, add tracks to
//! playlists.

use std::collections::BTreeSet;

use serde_json::{Value as Json, json};
use sustain_app_runtime::{
    ApplicationCommand, ApplicationRuntime, CommandOutcome, PlaylistFolderId, PlaylistId,
    PlaylistItem, TrackId,
};

use crate::input::{self, Object};
use crate::report::{InputProblem, Ran, Report, error_name};

/// A folder or a playlist to create, with what goes in it.
#[derive(Debug)]
pub(crate) enum NewItem {
    Folder { name: String, items: Vec<NewItem> },
    Playlist { name: String, tracks: Vec<TrackId> },
}

/// One line of input.
#[derive(Debug)]
pub(crate) enum PlaylistLine {
    Create {
        line: usize,
        parent: Option<PlaylistFolderId>,
        item: NewItem,
    },
    Add {
        line: usize,
        playlist_id: PlaylistId,
        tracks: Vec<TrackId>,
    },
}

impl PlaylistLine {
    const fn line(&self) -> usize {
        match self {
            Self::Create { line, .. } | Self::Add { line, .. } => *line,
        }
    }
}

/// The lines of `input`, or every problem found in them.
pub(crate) fn parse(input: &str) -> Result<Vec<PlaylistLine>, Vec<InputProblem>> {
    let mut lines = Vec::new();
    let mut problems = Vec::new();
    for (line, object) in input::objects(input) {
        match object.and_then(|object| playlist_line(line, &object)) {
            Ok(parsed) => lines.push(parsed),
            Err(problem) => problems.push(problem),
        }
    }
    if lines.is_empty() && problems.is_empty() {
        problems.push(InputProblem {
            line: None,
            message: "the input holds no folder or playlist".to_owned(),
        });
    }
    if problems.is_empty() {
        Ok(lines)
    } else {
        Err(problems)
    }
}

fn playlist_line(line: usize, object: &Object) -> Result<PlaylistLine, InputProblem> {
    if let Some(playlist_id) = object.get("playlist_id") {
        input::only_keys(line, object, &["playlist_id", "add_tracks"])?;
        let tracks = object
            .get("add_tracks")
            .ok_or_else(|| InputProblem::at(line, "has no 'add_tracks'"))?;
        return Ok(PlaylistLine::Add {
            line,
            playlist_id: input::playlist_id(line, "playlist_id", playlist_id)?,
            tracks: input::track_ids(line, "add_tracks", tracks)?,
        });
    }
    let parent = object
        .get("parent_folder_id")
        .map(|json| input::folder_id(line, "parent_folder_id", json))
        .transpose()?;
    Ok(PlaylistLine::Create {
        line,
        parent,
        item: new_item(line, object, true)?,
    })
}

fn new_item(line: usize, object: &Object, top_level: bool) -> Result<NewItem, InputProblem> {
    let parent_key: &[&str] = if top_level {
        &["parent_folder_id"]
    } else {
        &[]
    };
    if let Some(name) = object.get("folder") {
        input::only_keys(line, object, &[&["folder", "items"], parent_key].concat())?;
        let items = match object.get("items") {
            None => Vec::new(),
            Some(Json::Array(items)) => items
                .iter()
                .map(|item| match item {
                    Json::Object(item) => new_item(line, item, false),
                    _ => Err(InputProblem::at(
                        line,
                        "each of 'items' must be a folder or a playlist",
                    )),
                })
                .collect::<Result<Vec<_>, _>>()?,
            Some(_) => return Err(InputProblem::at(line, "'items' must be an array")),
        };
        return Ok(NewItem::Folder {
            name: item_name(line, "folder", name)?,
            items,
        });
    }
    if let Some(name) = object.get("playlist") {
        input::only_keys(
            line,
            object,
            &[&["playlist", "tracks"], parent_key].concat(),
        )?;
        let tracks = object
            .get("tracks")
            .map(|tracks| input::track_ids(line, "tracks", tracks))
            .transpose()?
            .unwrap_or_default();
        return Ok(NewItem::Playlist {
            name: item_name(line, "playlist", name)?,
            tracks,
        });
    }
    Err(InputProblem::at(
        line,
        "names no 'folder', 'playlist' or 'playlist_id'",
    ))
}

fn item_name(line: usize, key: &str, json: &Json) -> Result<String, InputProblem> {
    match json {
        Json::String(name) if !name.trim().is_empty() => Ok(name.clone()),
        _ => Err(InputProblem::at(
            line,
            format!("'{key}' must be a name that is not blank"),
        )),
    }
}

pub(crate) fn run(
    lines: Vec<PlaylistLine>,
    runtime: &mut ApplicationRuntime,
    dry_run: bool,
) -> Result<Ran, Report> {
    let problems = library_problems(&lines, runtime);
    if !problems.is_empty() {
        return Err(Report::invalid_input(&problems));
    }

    let mut report = Progress::default();
    for playlist_line in lines {
        let line = playlist_line.line();
        let outcome = match playlist_line {
            PlaylistLine::Create { parent, item, .. } => {
                create(runtime, dry_run, line, parent, &[], &item, &mut report)
            }
            PlaylistLine::Add {
                playlist_id,
                tracks,
                ..
            } => add(runtime, dry_run, line, playlist_id, tracks, &mut report),
        };
        if let Err(error) = outcome {
            report.failed.push(json!({ "line": line, "error": error }));
        }
    }
    let incomplete = !report.failed.is_empty();
    let mut output = json!({ "dry_run": dry_run, "failed": report.failed });
    if dry_run {
        output["to_create"] = Json::Array(report.created);
        output["to_add"] = Json::Array(report.added);
    } else {
        output["created"] = Json::Array(report.created);
        output["added"] = Json::Array(report.added);
    }
    Ok(Ran::new(output, incomplete, BTreeSet::new()))
}

#[derive(Default)]
struct Progress {
    created: Vec<Json>,
    added: Vec<Json>,
    failed: Vec<Json>,
}

/// What `lines` name that the library does not hold.
fn library_problems(lines: &[PlaylistLine], runtime: &ApplicationRuntime) -> Vec<InputProblem> {
    let mut problems = Vec::new();
    let unknown_tracks = |line: usize, tracks: &[TrackId], problems: &mut Vec<InputProblem>| {
        for track_id in tracks {
            if runtime.library_track(*track_id).is_none() {
                problems.push(InputProblem::at(
                    line,
                    format!("no track has id {}", track_id.get()),
                ));
            }
        }
    };
    for playlist_line in lines {
        match playlist_line {
            PlaylistLine::Create { line, parent, item } => {
                if let Some(parent) = parent
                    && !runtime
                        .playlist_folders()
                        .iter()
                        .any(|folder| folder.id == *parent)
                {
                    problems.push(InputProblem::at(
                        *line,
                        format!("no folder has id {}", parent.get()),
                    ));
                }
                let mut pending = vec![item];
                while let Some(item) = pending.pop() {
                    match item {
                        NewItem::Folder { items, .. } => pending.extend(items),
                        NewItem::Playlist { tracks, .. } => {
                            unknown_tracks(*line, tracks, &mut problems);
                        }
                    }
                }
            }
            PlaylistLine::Add {
                line,
                playlist_id,
                tracks,
            } => {
                if !runtime
                    .playlists()
                    .iter()
                    .any(|playlist| playlist.id == *playlist_id)
                {
                    problems.push(InputProblem::at(
                        *line,
                        format!("no playlist has id {}", playlist_id.get()),
                    ));
                }
                unknown_tracks(*line, tracks, &mut problems);
            }
        }
    }
    problems
}

/// Create `item` in `parent`, then what goes in it. `path` names the
/// folders it is in, from the top of the line.
fn create(
    runtime: &mut ApplicationRuntime,
    dry_run: bool,
    line: usize,
    parent: Option<PlaylistFolderId>,
    path: &[String],
    item: &NewItem,
    report: &mut Progress,
) -> Result<(), String> {
    let (kind, name) = match item {
        NewItem::Folder { name, .. } => ("folder", name),
        NewItem::Playlist { name, .. } => ("playlist", name),
    };
    let mut entry = json!({
        "line": line,
        "kind": kind,
        "name": name,
        "path": path,
    });
    let created = if dry_run {
        None
    } else {
        let command = match item {
            NewItem::Folder { name, .. } => ApplicationCommand::CreatePlaylistFolder {
                name: name.clone(),
                parent_folder_id: parent,
            },
            NewItem::Playlist { name, .. } => ApplicationCommand::CreatePlaylist {
                name: name.clone(),
                parent_folder_id: parent,
            },
        };
        match runtime.handle_command(command) {
            Ok(CommandOutcome::Created(created)) => Some(created),
            Ok(CommandOutcome::Done) => {
                return Err(format!("Sustain did not say which {kind} it created"));
            }
            Err(error) => return Err(error_name(&error)),
        }
    };
    if let Some(created) = created {
        entry["id"] = json!(item_id(created));
    }
    match item {
        NewItem::Folder { items, .. } => {
            report.created.push(entry);
            let folder = match created {
                Some(PlaylistItem::Folder(folder_id)) => Some(folder_id),
                _ => None,
            };
            let inner_path = [path, std::slice::from_ref(name)].concat();
            for inner in items {
                create(runtime, dry_run, line, folder, &inner_path, inner, report)?;
            }
            Ok(())
        }
        NewItem::Playlist { tracks, .. } => {
            entry["tracks"] = json!(tracks.len());
            report.created.push(entry);
            match created {
                Some(PlaylistItem::Playlist(playlist_id)) if !tracks.is_empty() => runtime
                    .handle_command(ApplicationCommand::AddTracksToPlaylist {
                        playlist_id,
                        track_ids: tracks.clone(),
                    })
                    .map(|_| ())
                    .map_err(|error| error_name(&error)),
                _ => Ok(()),
            }
        }
    }
}

fn add(
    runtime: &mut ApplicationRuntime,
    dry_run: bool,
    line: usize,
    playlist_id: PlaylistId,
    tracks: Vec<TrackId>,
    report: &mut Progress,
) -> Result<(), String> {
    let count = tracks.len();
    if !dry_run {
        runtime
            .handle_command(ApplicationCommand::AddTracksToPlaylist {
                playlist_id,
                track_ids: tracks,
            })
            .map_err(|error| error_name(&error))?;
    }
    report.added.push(json!({
        "line": line,
        "playlist_id": playlist_id.get(),
        "tracks": count,
    }));
    Ok(())
}

const fn item_id(item: PlaylistItem) -> i64 {
    match item {
        PlaylistItem::Playlist(id) => id.get(),
        PlaylistItem::Folder(id) => id.get(),
        PlaylistItem::SmartPlaylist(id) => id.get(),
    }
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
    fn a_line_creates_a_folder_with_what_it_holds() {
        let lines = parse(
            r#"{"folder":"Rock","parent_folder_id":3,"items":[{"folder":"70s","items":[{"playlist":"Best","tracks":[1,2]}]}]}"#,
        )
        .unwrap_or_else(|problems| panic!("{problems:?}"));
        let [PlaylistLine::Create { parent, item, .. }] = lines.as_slice() else {
            panic!("{lines:?}");
        };
        assert_eq!(parent.map(PlaylistFolderId::get), Some(3));
        let NewItem::Folder { name, items } = item else {
            panic!("{item:?}");
        };
        assert_eq!(name, "Rock");
        let [NewItem::Folder { items, .. }] = items.as_slice() else {
            panic!("{items:?}");
        };
        let [NewItem::Playlist { name, tracks }] = items.as_slice() else {
            panic!("{items:?}");
        };
        assert_eq!(name, "Best");
        assert_eq!(tracks.iter().map(|id| id.get()).collect::<Vec<_>>(), [1, 2]);
    }

    #[test]
    fn a_line_adds_tracks_to_a_playlist() {
        let lines = parse(r#"{"playlist_id":12,"add_tracks":[7]}"#)
            .unwrap_or_else(|problems| panic!("{problems:?}"));
        assert!(matches!(
            lines.as_slice(),
            [PlaylistLine::Add { playlist_id, tracks, .. }]
                if playlist_id.get() == 12 && tracks.len() == 1
        ));
    }

    #[test]
    fn a_line_that_is_no_item_is_refused() {
        assert_eq!(
            problems(r#"{"folder":"A","items":[{"playlist":"B","parent_folder_id":3}]}"#),
            ["has an unknown key 'parent_folder_id'; it takes playlist, tracks"]
        );
        assert_eq!(
            problems(r#"{"playlist":"  "}"#),
            ["'playlist' must be a name that is not blank"]
        );
        assert_eq!(problems(r#"{"playlist_id":12}"#), ["has no 'add_tracks'"]);
        assert_eq!(
            problems(r#"{"name":"A"}"#),
            ["names no 'folder', 'playlist' or 'playlist_id'"]
        );
    }
}
