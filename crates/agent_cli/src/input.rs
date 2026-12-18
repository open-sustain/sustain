// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! Reading the input a command takes: one JSON object per line.

use std::collections::BTreeSet;

use serde_json::{Map, Value as Json};
use sustain_app_runtime::{PlaylistFolderId, PlaylistId, TrackId};

use crate::report::InputProblem;

pub(crate) type Object = Map<String, Json>;

/// Each non-blank line of `input` with its number, counted from 1, as the
/// JSON object it holds.
pub(crate) fn objects(input: &str) -> Vec<(usize, Result<Object, InputProblem>)> {
    input
        .lines()
        .enumerate()
        .map(|(index, text)| (index + 1, text))
        .filter(|(_, text)| !text.trim().is_empty())
        .map(|(line, text)| {
            let object = match serde_json::from_str::<Json>(text) {
                Ok(Json::Object(object)) => Ok(object),
                Ok(_) => Err(InputProblem::at(line, "is not a JSON object")),
                Err(error) => Err(InputProblem::at(line, format!("is not JSON: {error}"))),
            };
            (line, object)
        })
        .collect()
}

/// Refuse any key of `object` outside `allowed`.
pub(crate) fn only_keys(
    line: usize,
    object: &Object,
    allowed: &[&str],
) -> Result<(), InputProblem> {
    match object.keys().find(|key| !allowed.contains(&key.as_str())) {
        Some(key) => Err(InputProblem::at(
            line,
            format!(
                "has an unknown key '{key}'; it takes {}",
                allowed.join(", ")
            ),
        )),
        None => Ok(()),
    }
}

fn positive_id<T>(
    line: usize,
    key: &str,
    json: &Json,
    id: fn(i64) -> Option<T>,
) -> Result<T, InputProblem> {
    json.as_i64()
        .and_then(id)
        .ok_or_else(|| InputProblem::at(line, format!("'{key}' must be a positive whole number")))
}

pub(crate) fn track_id(line: usize, key: &str, json: &Json) -> Result<TrackId, InputProblem> {
    positive_id(line, key, json, TrackId::new)
}

pub(crate) fn playlist_id(line: usize, key: &str, json: &Json) -> Result<PlaylistId, InputProblem> {
    positive_id(line, key, json, PlaylistId::new)
}

pub(crate) fn folder_id(
    line: usize,
    key: &str,
    json: &Json,
) -> Result<PlaylistFolderId, InputProblem> {
    positive_id(line, key, json, PlaylistFolderId::new)
}

/// The track ids of a JSON array, in order, each once.
pub(crate) fn track_ids(line: usize, key: &str, json: &Json) -> Result<Vec<TrackId>, InputProblem> {
    let Json::Array(items) = json else {
        return Err(InputProblem::at(
            line,
            format!("'{key}' must be an array of track ids"),
        ));
    };
    let mut seen = BTreeSet::new();
    items
        .iter()
        .map(|item| {
            let id = track_id(line, key, item)?;
            if seen.insert(id) {
                Ok(id)
            } else {
                Err(InputProblem::at(
                    line,
                    format!("'{key}' names track {} twice", id.get()),
                ))
            }
        })
        .collect()
}
