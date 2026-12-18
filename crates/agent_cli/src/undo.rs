// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! The undo file an `edit` run leaves: the lines that put back what it
//! changed, in the input `edit` takes.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, json};
use sustain_app_runtime::TrackId;

use crate::edit::Change;
use crate::fields::Field;
use crate::value::Value;

/// Collects the lines that undo a run, in a file of their own under the
/// library's undo folder, made at the first line.
pub(crate) struct UndoLog {
    directory: PathBuf,
    file: Option<(PathBuf, BufWriter<File>)>,
}

impl UndoLog {
    pub(crate) fn new(directory: PathBuf) -> Self {
        Self {
            directory,
            file: None,
        }
    }

    /// Record what undoes `changes` to `track_id`: each field back to
    /// what it held, as long as it still holds what the change gave it.
    pub(crate) fn record(&mut self, track_id: TrackId, changes: &[Change]) -> io::Result<()> {
        let mut expect = Map::new();
        let mut set = Map::new();
        for change in changes {
            if let Some(restored) = restoring_value(change.field, &change.before) {
                expect.insert(change.field.name().to_owned(), change.after.to_json());
                set.insert(change.field.name().to_owned(), restored.to_json());
            }
        }
        if set.is_empty() {
            return Ok(());
        }
        let line = json!({ "id": track_id.get(), "expect": expect, "set": set });
        let writer = self.writer()?;
        writeln!(writer, "{line}")?;
        writer.flush()
    }

    /// The undo file, saved to disk; `None` when the run changed nothing.
    pub(crate) fn finish(self) -> io::Result<Option<PathBuf>> {
        match self.file {
            Some((path, writer)) => {
                writer
                    .into_inner()
                    .map_err(io::IntoInnerError::into_error)?
                    .sync_all()?;
                Ok(Some(path))
            }
            None => Ok(None),
        }
    }

    fn writer(&mut self) -> io::Result<&mut BufWriter<File>> {
        let open = match self.file.take() {
            Some(open) => open,
            None => {
                fs::create_dir_all(&self.directory)?;
                let (path, file) = new_file(&self.directory)?;
                (path, BufWriter::new(file))
            }
        };
        let (_, writer) = self.file.insert(open);
        Ok(writer)
    }
}

/// The value that gives `field` back what it held, `before`. Blank text
/// is no value to the library, so it comes back as none; a track that had
/// no date added cannot be given none again, so that field is not undone.
fn restoring_value(field: Field, before: &Value) -> Option<Value> {
    match field.assignment(before) {
        Ok(_) => Some(before.clone()),
        Err(_) => {
            matches!(before, Value::Text(text) if text.trim().is_empty()).then_some(Value::Null)
        }
    }
}

/// A file of its own in `directory`, named by when it was made.
fn new_file(directory: &Path) -> io::Result<(PathBuf, File)> {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    let stem = format!("edit-{seconds}-{}", std::process::id());
    let mut attempt = 1;
    loop {
        let name = if attempt == 1 {
            format!("{stem}.ndjson")
        } else {
            format!("{stem}-{attempt}.ndjson")
        };
        let path = directory.join(name);
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => attempt += 1,
            Err(error) => return Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::restoring_value;
    use crate::fields::Field;
    use crate::value::Value;

    #[test]
    fn a_field_goes_back_to_what_it_held() {
        let before = Value::Text("Track - Dub Mix".to_owned());
        assert_eq!(restoring_value(Field::Title, &before), Some(before));
        assert_eq!(
            restoring_value(Field::Title, &Value::Text(" ".to_owned())),
            Some(Value::Null),
            "blank text is no value"
        );
        assert_eq!(
            restoring_value(Field::DateAddedAtUnix, &Value::Null),
            None,
            "a date added cannot be taken away"
        );
    }
}
