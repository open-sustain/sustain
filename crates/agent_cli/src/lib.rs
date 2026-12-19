// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! `sustain agent`: the command line through which an AI agent changes a
//! Sustain library (#506).
//!
//! An agent reads the library database directly, read-only, and changes
//! the library only through these commands. Each one goes through the
//! runtime's commands, as the window does, so the database changes first,
//! the file tags follow through the durable tag-mirror outbox, and a
//! managed library moves its files as it would for an edit made by hand.
//! The agent decides what to change; Sustain checks and applies it.
//!
//! Every command prints one JSON object and exits with an [`ExitStatus`].

mod add;
mod artwork;
mod edit;
mod fields;
mod input;
mod merge;
mod playlists;
mod replace_audio;
mod report;
mod undo;
mod value;

use std::collections::BTreeSet;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use serde_json::{Value as Json, json};
use sustain_app_runtime::{ApplicationRuntime, MetadataWriteOutcome, MetadataWriterEvent, TrackId};

pub use report::{ExitStatus, Report};

use crate::fields::{Field, Table};
use crate::report::{InputProblem, Ran};
use crate::undo::UndoLog;

/// A `sustain agent` command line.
#[derive(Debug, Eq, PartialEq)]
pub enum AgentCommand {
    Help,
    Schema,
    /// Quit the Sustain open on the library, and wait until it is gone.
    Close,
    /// A command that changes the library, which needs Sustain closed.
    Change(LibraryChange),
}

/// A command that changes the library.
#[derive(Debug, Eq, PartialEq)]
pub struct LibraryChange {
    action: Action,
    dry_run: bool,
}

#[derive(Debug, Eq, PartialEq)]
enum Action {
    Add(Input),
    Edit(Input),
    Artwork {
        track_ids: Vec<TrackId>,
        image: Option<PathBuf>,
    },
    Merge(Input),
    Playlist(Input),
    ReplaceAudio(Input),
}

/// Where a command reads its lines from.
#[derive(Debug, Eq, PartialEq)]
enum Input {
    Stdin,
    File(PathBuf),
}

impl AgentCommand {
    /// Parse the arguments after `agent`; a [`Report`] when they are not a
    /// command.
    pub fn parse(arguments: &[String]) -> Result<Self, Report> {
        let Some((command, options)) = arguments.split_first() else {
            return Ok(Self::Help);
        };
        let options = Options::parse(options).map_err(|message| usage(&message))?;
        let simple = |command| {
            if options.is_empty() {
                Ok(command)
            } else {
                Err(usage("this command takes no option"))
            }
        };
        match command.as_str() {
            "help" | "--help" | "-h" => simple(Self::Help),
            "schema" => simple(Self::Schema),
            "close" => simple(Self::Close),
            "add" | "edit" | "merge" | "playlist" | "replace-audio" => {
                options.only(&["--file", "--dry-run"])?;
                let input = options.input();
                let action = match command.as_str() {
                    "add" => Action::Add(input),
                    "edit" => Action::Edit(input),
                    "merge" => Action::Merge(input),
                    "playlist" => Action::Playlist(input),
                    _ => Action::ReplaceAudio(input),
                };
                Ok(Self::Change(LibraryChange {
                    action,
                    dry_run: options.dry_run,
                }))
            }
            "artwork" => {
                options.only(&["--tracks", "--file", "--clear", "--dry-run"])?;
                let track_ids = options
                    .tracks
                    .clone()
                    .ok_or_else(|| usage("artwork needs --tracks"))?;
                let image = match (&options.file, options.clear) {
                    (Some(file), false) => Some(file.clone()),
                    (None, true) => None,
                    _ => return Err(usage("artwork takes either --file IMAGE or --clear")),
                };
                Ok(Self::Change(LibraryChange {
                    action: Action::Artwork { track_ids, image },
                    dry_run: options.dry_run,
                }))
            }
            other => Err(usage(&format!("'{other}' is not a command"))),
        }
    }
}

fn usage(message: &str) -> Report {
    Report::error(
        ExitStatus::InvalidInput,
        "invalid_command_line",
        format!("{message}. `sustain agent --help` describes the commands."),
    )
}

/// The options a command line gave, before the command checks them.
#[derive(Debug, Default)]
struct Options {
    given: Vec<&'static str>,
    file: Option<PathBuf>,
    tracks: Option<Vec<TrackId>>,
    clear: bool,
    dry_run: bool,
}

impl Options {
    fn parse(arguments: &[String]) -> Result<Self, String> {
        let mut options = Self::default();
        let mut arguments = arguments.iter();
        while let Some(argument) = arguments.next() {
            let (name, inline) = match argument.split_once('=') {
                Some((name, value)) => (name, Some(value.to_owned())),
                None => (argument.as_str(), None),
            };
            let mut value = || {
                inline
                    .clone()
                    .or_else(|| arguments.next().cloned())
                    .ok_or_else(|| format!("{name} needs a value"))
            };
            let given = match name {
                "--file" => {
                    options.file = Some(PathBuf::from(value()?));
                    "--file"
                }
                "--tracks" => {
                    options.tracks = Some(track_list(&value()?)?);
                    "--tracks"
                }
                "--clear" if inline.is_none() => {
                    options.clear = true;
                    "--clear"
                }
                "--dry-run" if inline.is_none() => {
                    options.dry_run = true;
                    "--dry-run"
                }
                _ => return Err(format!("'{argument}' is not an option")),
            };
            if options.given.contains(&given) {
                return Err(format!("{given} is given twice"));
            }
            options.given.push(given);
        }
        Ok(options)
    }

    fn is_empty(&self) -> bool {
        self.given.is_empty()
    }

    fn only(&self, allowed: &[&str]) -> Result<(), Report> {
        match self.given.iter().find(|given| !allowed.contains(given)) {
            Some(given) => Err(usage(&format!("this command does not take {given}"))),
            None => Ok(()),
        }
    }

    fn input(&self) -> Input {
        self.file.clone().map_or(Input::Stdin, Input::File)
    }
}

/// `1,2,3`: track ids, each once.
fn track_list(text: &str) -> Result<Vec<TrackId>, String> {
    let mut seen = BTreeSet::new();
    text.split(',')
        .map(|id| {
            let id = id
                .trim()
                .parse::<i64>()
                .ok()
                .and_then(TrackId::new)
                .ok_or_else(|| {
                    format!("--tracks takes track ids separated by commas, not '{text}'")
                })?;
            if seen.insert(id) {
                Ok(id)
            } else {
                Err(format!("--tracks names track {} twice", id.get()))
            }
        })
        .collect()
}

/// Where `edit` saves the lines that undo each run on the database at
/// `database_path`: in a folder of its own beside it, named after it as
/// SQLite names its journal (`library.sqlite-agent-undo`).
pub fn undo_folder(database_path: &Path) -> PathBuf {
    let mut name = database_path.as_os_str().to_os_string();
    name.push("-agent-undo");
    PathBuf::from(name)
}

/// A command that changes the library, refused because `holder`, a Sustain
/// process, holds the library or its settings.
pub fn sustain_running(holder: &str) -> Report {
    Report::error(
        ExitStatus::SustainRunning,
        "sustain_running",
        format!(
            "Sustain is open ({holder}); nothing was changed. Ask the user to close Sustain, or, \
             with their consent (it stops the music), run `sustain agent close`; then run this \
             command again."
        ),
    )
}

/// What `sustain agent close` found.
#[derive(Debug)]
pub enum Closing {
    /// No Sustain holds the library.
    NotOpen,
    /// Sustain quit when asked.
    Closed,
    /// What holds the library is no Sustain window, but a Sustain command
    /// run from a terminal, which cannot be asked to quit.
    NoWindow,
    /// Sustain took the request, but still holds the library.
    StillOpen,
    /// The request could not be sent: why.
    RequestFailed(String),
}

impl Closing {
    pub fn report(&self) -> Report {
        match self {
            Self::NotOpen => Report::success(json!({ "closed": false, "was_open": false })),
            Self::Closed => Report::success(json!({ "closed": true, "was_open": true })),
            Self::NoWindow => Report::error(
                ExitStatus::Failure,
                "no_window",
                "The library is held by a Sustain command run from a terminal, not by the \
                 Sustain window, and cannot be asked to quit. Wait until it has finished.",
            ),
            Self::StillOpen => Report::error(
                ExitStatus::Failure,
                "still_open",
                "Sustain was asked to quit but is still open; it may be asking the user \
                 something. Ask the user to close it.",
            ),
            Self::RequestFailed(reason) => Report::error(
                ExitStatus::Failure,
                "close_request_failed",
                format!("Sustain could not be asked to quit ({reason}). Ask the user to close it."),
            ),
        }
    }
}

/// What a command that changes the library will do, its input read and
/// checked before the library is opened.
#[derive(Debug)]
pub struct PreparedChange {
    work: Work,
    dry_run: bool,
}

#[derive(Debug)]
enum Work {
    Add(Vec<add::AddLine>),
    Edit(Vec<edit::EditLine>),
    Artwork(artwork::ArtworkRequest),
    Merge(Vec<merge::MergeLine>),
    Playlist(Vec<playlists::PlaylistLine>),
    ReplaceAudio(Vec<replace_audio::ReplaceAudioLine>),
}

impl LibraryChange {
    /// Read and check the command's input; `stdin` is read when the command
    /// takes its lines from there.
    pub fn prepare(self, stdin: impl Read) -> Result<PreparedChange, Report> {
        let work = match self.action {
            Action::Add(input) => Work::Add(add::parse(&read(&input, stdin)?).map_err(invalid)?),
            Action::Edit(input) => Work::Edit(edit::parse(&read(&input, stdin)?).map_err(invalid)?),
            Action::Merge(input) => {
                Work::Merge(merge::parse(&read(&input, stdin)?).map_err(invalid)?)
            }
            Action::Playlist(input) => {
                Work::Playlist(playlists::parse(&read(&input, stdin)?).map_err(invalid)?)
            }
            Action::ReplaceAudio(input) => {
                Work::ReplaceAudio(replace_audio::parse(&read(&input, stdin)?).map_err(invalid)?)
            }
            Action::Artwork { track_ids, image } => Work::Artwork(artwork::ArtworkRequest {
                track_ids,
                image: image.as_deref().map(read_image).transpose()?,
            }),
        };
        Ok(PreparedChange {
            work,
            dry_run: self.dry_run,
        })
    }
}

fn invalid(problems: Vec<InputProblem>) -> Report {
    Report::invalid_input(&problems)
}

fn read(input: &Input, mut stdin: impl Read) -> Result<String, Report> {
    let unreadable = |source: &str, error: io::Error| {
        Report::error(
            ExitStatus::InvalidInput,
            "unreadable_input",
            format!("{source} could not be read as UTF-8 text: {error}"),
        )
    };
    match input {
        Input::Stdin => {
            let mut text = String::new();
            stdin
                .read_to_string(&mut text)
                .map_err(|error| unreadable("standard input", error))?;
            Ok(text)
        }
        Input::File(path) => {
            fs::read_to_string(path).map_err(|error| unreadable(&path.display().to_string(), error))
        }
    }
}

fn read_image(path: &Path) -> Result<artwork::Image, Report> {
    let refused =
        |message: String| Report::error(ExitStatus::InvalidInput, "invalid_image", message);
    let bytes = fs::read(path)
        .map_err(|error| refused(format!("{} could not be read: {error}", path.display())))?;
    let dimensions = sustain_artwork::validate_encoded_artwork(&bytes).map_err(|error| {
        refused(format!(
            "{} is not an image Sustain embeds: {error:?}",
            path.display()
        ))
    })?;
    Ok(artwork::Image { bytes, dimensions })
}

impl PreparedChange {
    /// Make the change to the library `runtime` holds, or, in a dry run,
    /// say what it would be. `undo_directory` is where an `edit` saves the
    /// lines that undo it: the [`undo_folder`] of the library's database.
    pub fn run(self, runtime: &mut ApplicationRuntime, undo_directory: &Path) -> Report {
        let (sender, tag_writes) = async_channel::unbounded();
        runtime.set_metadata_writer_event_sink(sender);
        let mut undo = UndoLog::new(undo_directory.to_path_buf());
        let ran = match self.work {
            Work::Add(lines) => add::run(lines, runtime, self.dry_run),
            Work::Edit(lines) => edit::run(&lines, runtime, self.dry_run, &mut undo),
            Work::Artwork(request) => artwork::run(request, runtime, self.dry_run),
            Work::Merge(lines) => merge::run(lines, runtime, self.dry_run),
            Work::Playlist(lines) => playlists::run(lines, runtime, self.dry_run),
            Work::ReplaceAudio(lines) => replace_audio::run(lines, runtime, self.dry_run),
        };
        let mut ran = match ran {
            Ok(ran) => ran,
            Err(report) => return report,
        };
        if !self.dry_run {
            let mut events = Vec::new();
            while let Ok(event) = tag_writes.try_recv() {
                events.push(event);
            }
            report_tag_writes(&mut ran, &events);
        }
        match undo.finish() {
            Ok(path) => {
                if !self.dry_run {
                    ran.output["undo_file"] = json!(path.map(|path| path.display().to_string()));
                }
            }
            Err(error) => {
                ran.output["undo_file_error"] = json!(error.to_string());
                ran.status = ExitStatus::Failure;
            }
        }
        let mut report = Report::success(ran.output);
        report.status = ran.status;
        report
    }
}

/// Tell the tag writes made for the tracks the command changed: the ones
/// that failed and the ones whose file went missing wait in the outbox,
/// and Sustain retries them when it next runs.
fn report_tag_writes(ran: &mut Ran, events: &[MetadataWriterEvent]) {
    let mut failed = BTreeSet::new();
    let mut file_missing = BTreeSet::new();
    for event in events {
        if let MetadataWriterEvent::Mirror(result) = event
            && ran.retagged.contains(&result.track_id)
        {
            match result.outcome {
                MetadataWriteOutcome::Succeeded => {}
                MetadataWriteOutcome::Failed => {
                    failed.insert(result.track_id.get());
                }
                MetadataWriteOutcome::DeferredMissing => {
                    file_missing.insert(result.track_id.get());
                }
            }
        }
    }
    if !failed.is_empty() || !file_missing.is_empty() {
        ran.status = match ran.status {
            ExitStatus::Success => ExitStatus::Incomplete,
            status => status,
        };
    }
    ran.output["tag_writes"] = json!({
        "failed": failed,
        "file_missing": file_missing,
        "note": "The library holds every change. A tag write that failed, or whose file is missing, waits and is retried when Sustain next runs.",
    });
}

/// Where the library Sustain works on is.
pub struct Locations<'a> {
    pub database: &'a Path,
    pub settings: &'a Path,
    /// `None` when the settings name no library folder.
    pub library_folder: Option<&'a Path>,
}

/// `sustain agent --help`: what an agent must know before it touches the
/// library, and the commands.
pub fn help(locations: &Locations<'_>) -> String {
    let database = locations.database.display();
    let library_folder = locations.library_folder.map_or_else(
        || "(none set)".to_owned(),
        |folder| folder.display().to_string(),
    );
    format!(
        "\
sustain agent: change a Sustain music library, for AI agents.

THE LIBRARY, AND HOW TO CHANGE IT (read this first)
  Database:        {database}
  Library folder:  {library_folder}
                   (tracks.relative_path is relative to it)
  Settings:        {settings}

  * The SQLite database is the source of truth. Sustain reads a file's tags
    once, when the file is added to the library, and never again: editing
    tags with another tool changes nothing in Sustain, and Sustain may write
    over them the next time it writes that track's tags.
  * Sustain writes its edits back to the files' tags itself, for other
    players. Play and skip counts and dates, the date added, the checked
    state and the playback options stay in the database only.
  * READ the database directly, read-only. It is safe while Sustain is open:
        sqlite3 \"file:{database}?mode=ro\"
    The schema is Sustain's own and changes between versions: read it
    (PRAGMA table_info(tracks)) rather than assume it.
  * NEVER write to the database, and never edit, move or delete the audio
    files. Change the library only with the commands below: they keep the
    database, the file tags and the files' places together.
  * The commands below that change the library need Sustain closed. While it
    is open they exit with status 3 and change nothing. Ask the user to
    close Sustain, or, with their consent (it stops the music), run
    `sustain agent close`.

COMMANDS
  add [--file F] [--dry-run]
      Add audio files to the library, as Add to Library does. One JSON object
      per line, naming a file or a folder of them:
        {{\"path\":\"/home/me/Downloads/Album\"}}
      A library Sustain keeps organized copies the files in and leaves them
      where they are; one that references its files only adds those in the
      library folder. Files the library already holds are skipped. Sustain
      reads their tags now, once: fix them afterwards with edit. The new
      tracks are printed with their ids.
  edit [--file F] [--dry-run]
      Change track fields. One JSON object per line, on standard input or in F:
        {{\"id\":42,\"expect\":{{\"title\":\"X - Dub Mix\"}},\"set\":{{\"title\":\"X (Dub Mix)\"}}}}
      A field is named after its column and holds what the column holds: text,
      a whole number, or null; a flag is 1 or 0. `expect` is what you read, and
      names every field of `set`. Each field is judged alone: already as `set`,
      it is done; as `expect`, it changes; anything else refuses the whole
      line, as the track changed since you read it. Running a file again is
      safe. A run that changes something saves the lines that undo it, and
      prints that file: `sustain agent edit --file <it>` undoes the run.
  artwork --tracks ID,ID,... (--file IMAGE | --clear) [--dry-run]
      Embed IMAGE as the cover of these tracks, or remove their cover. Not undone.
  merge [--file F] [--dry-run]
      Merge duplicate tracks into one. One JSON object per line:
        {{\"tracks\":[11,12],\"audio\":11,\"artwork\":12,\"rating\":11,\"metadata\":{{\"title\":12}}}}
      The track whose audio is kept stays, with the metadata, artwork and
      rating taken from the tracks you chose; plays and skips add up and its
      playlists keep their places. The other tracks leave the library and
      their files are DELETED. A choice left out is made as Sustain's merge
      dialog makes it. A merge cannot be undone: dry-run it first.
  replace-audio [--file F] [--dry-run]
      Replace the audio of tracks with better copies, keeping the tracks: their
      tags, cover, rating, plays, skips and playlists. One JSON object per line:
        {{\"id\":42,\"audio\":\"/home/me/new/42.flac\",\"expect\":{{\"relative_path\":\"A/B/01 X.mp3\"}}}}
      `audio` is the absolute path of the new file, which is copied, not moved;
      a file that is already a track's is refused: merge the two tracks instead.
      `expect` is the relative_path you read. The copy gets the track's tags
      and cover, and the old file goes to the trash. Sustain only checks that
      the new file is audio: compare the lengths and bitrates the dry run
      prints before you replace. The current length is the library's, which
      keeps whole seconds; the new file's is read to the millisecond.
  playlist [--file F] [--dry-run]
      Create folders and playlists, or add tracks to a playlist. One JSON
      object per line:
        {{\"folder\":\"Rock\",\"parent_folder_id\":3,\"items\":[{{\"playlist\":\"Best\",\"tracks\":[1,2]}}]}}
        {{\"playlist\":\"Mix\",\"tracks\":[5,6]}}
        {{\"playlist_id\":12,\"add_tracks\":[7]}}
      The new ids are printed. Running a file again creates its items again.
  close
      Quit the Sustain open on this library, and wait until it has exited.
  schema
      Every field and every input, as JSON.

OUTPUT
  Every command prints one JSON object; \"ok\" says whether it ran. A dry run
  checks everything, prints what would change, and changes nothing.
  Exit status: 0 done; 1 could not run; 2 invalid command line or input,
  nothing changed; 3 Sustain is open, nothing changed; 4 ran, but some
  changes were refused or failed, as the output says.

Options that choose the library go before `agent`: sustain [--database PATH]
[--config PATH] [--dev] agent ...
",
        settings = locations.settings.display(),
    )
}

/// `sustain agent schema`: every field `edit` changes and every input, for
/// a program to read.
pub fn schema() -> Report {
    let fields: Vec<Json> = Field::ALL
        .into_iter()
        .map(|field| {
            let (sqlite_type, accepts) = field.description();
            json!({
                "name": field.name(),
                "table": field.table().name(),
                "sqlite_type": sqlite_type,
                "accepts": accepts,
                "writes_file_tags": field.writes_tags(),
                "merge_chooses": merge::merged_field(field).is_some(),
            })
        })
        .collect();
    Report::success(json!({
        "fields": fields,
        "playback_defaults": {
            "table": Table::TrackPlaybackOptions.name(),
            "note": "A track without a row there plays with volume_adjustment_percent 0, start_ms null, stop_ms null and skip_when_shuffling 0.",
        },
        "commands": {
            "add": {
                "input": "one JSON object per line",
                "line": { "path": "the absolute path of an audio file or a folder" },
                "rules": [
                    "an organized library copies the files in; one that references its files adds only those in the library folder",
                    "files the library already holds are skipped",
                ],
            },
            "edit": {
                "input": "one JSON object per line",
                "line": { "id": "track id", "expect": "{field: value read}", "set": "{field: new value}" },
                "rules": [
                    "expect names exactly the fields of set",
                    "one line per track",
                    "a field already as set is done; as expect, it changes; anything else refuses the line",
                    "text in set is never blank: null clears a field",
                ],
            },
            "artwork": {
                "options": "--tracks ID,ID,... (--file IMAGE | --clear)",
            },
            "merge": {
                "input": "one JSON object per line",
                "line": {
                    "tracks": "[track id, ...], two or more",
                    "audio": "optional: the track whose file and row are kept",
                    "artwork": "optional",
                    "rating": "optional",
                    "metadata": "optional: {field: track id} for the fields where merge_chooses",
                },
            },
            "replace-audio": {
                "input": "one JSON object per line",
                "line": {
                    "id": "track id",
                    "audio": "the absolute path of the new audio file",
                    "expect": "{\"relative_path\": the track's relative_path as read}",
                },
                "rules": [
                    "one line per track, and one per file",
                    "a file that is already a track's is refused: merge instead",
                    "the new file is copied, not moved",
                    "the replaced file goes to the trash",
                ],
            },
            "playlist": {
                "input": "one JSON object per line",
                "lines": [
                    { "folder": "name", "parent_folder_id": "optional folder id", "items": "optional [folder or playlist objects, without parent_folder_id]" },
                    { "playlist": "name", "parent_folder_id": "optional folder id", "tracks": "optional [track id, ...]" },
                    { "playlist_id": "playlist id", "add_tracks": "[track id, ...]" },
                ],
            },
        },
        "exit_status": {
            "0": "done",
            "1": "could not run",
            "2": "invalid command line or input; nothing changed",
            "3": "Sustain is open on the library; nothing changed",
            "4": "ran, but some changes were refused or failed",
        },
    }))
}

#[cfg(test)]
#[allow(clippy::panic, reason = "test failures use panic! to report context")]
mod tests {
    use super::*;

    fn parse(arguments: &[&str]) -> Result<AgentCommand, Report> {
        let arguments: Vec<String> = arguments
            .iter()
            .map(|&argument| argument.to_owned())
            .collect();
        AgentCommand::parse(&arguments)
    }

    fn refusal(arguments: &[&str]) -> String {
        match parse(arguments) {
            Ok(command) => panic!("{arguments:?} parsed as {command:?}"),
            Err(report) => {
                assert_eq!(report.status, ExitStatus::InvalidInput);
                report.output["error"]["message"]
                    .as_str()
                    .expect("a message")
                    .to_owned()
            }
        }
    }

    fn track_ids(ids: &[i64]) -> Vec<TrackId> {
        ids.iter()
            .map(|&id| TrackId::new(id).expect("an id"))
            .collect()
    }

    #[test]
    fn no_command_is_the_help() {
        assert_eq!(parse(&[]).ok(), Some(AgentCommand::Help));
        for help in ["help", "--help", "-h"] {
            assert_eq!(parse(&[help]).ok(), Some(AgentCommand::Help));
        }
        assert_eq!(parse(&["schema"]).ok(), Some(AgentCommand::Schema));
        assert_eq!(parse(&["close"]).ok(), Some(AgentCommand::Close));
        assert!(refusal(&["close", "--dry-run"]).starts_with("this command takes no option"));
    }

    #[test]
    fn a_change_reads_its_lines_from_a_file_or_standard_input() {
        assert_eq!(
            parse(&["edit", "--dry-run", "--file=lines.ndjson"]).ok(),
            Some(AgentCommand::Change(LibraryChange {
                action: Action::Edit(Input::File(PathBuf::from("lines.ndjson"))),
                dry_run: true,
            }))
        );
        assert_eq!(
            parse(&["add", "--file", "paths.ndjson"]).ok(),
            Some(AgentCommand::Change(LibraryChange {
                action: Action::Add(Input::File(PathBuf::from("paths.ndjson"))),
                dry_run: false,
            }))
        );
        assert_eq!(
            parse(&["merge"]).ok(),
            Some(AgentCommand::Change(LibraryChange {
                action: Action::Merge(Input::Stdin),
                dry_run: false,
            }))
        );
        assert_eq!(
            parse(&[
                "replace-audio",
                "--file",
                "replacements.ndjson",
                "--dry-run"
            ])
            .ok(),
            Some(AgentCommand::Change(LibraryChange {
                action: Action::ReplaceAudio(Input::File(PathBuf::from("replacements.ndjson"))),
                dry_run: true,
            }))
        );
        assert!(
            refusal(&["playlist", "--tracks", "1"])
                .starts_with("this command does not take --tracks")
        );
        assert!(
            refusal(&["edit", "--dry-run", "--dry-run"]).starts_with("--dry-run is given twice")
        );
        assert!(refusal(&["edit", "--file"]).starts_with("--file needs a value"));
        assert!(refusal(&["rename"]).starts_with("'rename' is not a command"));
    }

    #[test]
    fn artwork_names_its_tracks_and_either_an_image_or_none() {
        assert_eq!(
            parse(&["artwork", "--tracks", "3,1", "--file", "cover.jpg"]).ok(),
            Some(AgentCommand::Change(LibraryChange {
                action: Action::Artwork {
                    track_ids: track_ids(&[3, 1]),
                    image: Some(PathBuf::from("cover.jpg")),
                },
                dry_run: false,
            }))
        );
        assert_eq!(
            parse(&["artwork", "--tracks=2", "--clear", "--dry-run"]).ok(),
            Some(AgentCommand::Change(LibraryChange {
                action: Action::Artwork {
                    track_ids: track_ids(&[2]),
                    image: None,
                },
                dry_run: true,
            }))
        );
        assert!(refusal(&["artwork", "--clear"]).starts_with("artwork needs --tracks"));
        assert!(
            refusal(&["artwork", "--tracks", "1", "--clear", "--file", "a.png"])
                .starts_with("artwork takes either --file IMAGE or --clear")
        );
        assert!(
            refusal(&["artwork", "--tracks", "1,x", "--clear"])
                .starts_with("--tracks takes track ids")
        );
        assert!(
            refusal(&["artwork", "--tracks", "1,1", "--clear"])
                .starts_with("--tracks names track 1 twice")
        );
    }

    #[test]
    fn an_image_sustain_does_not_embed_is_refused_before_the_library_is_opened() {
        let folder =
            std::env::temp_dir().join(format!("sustain-agent-image-{}", std::process::id()));
        fs::create_dir_all(&folder).expect("create the folder");
        let not_an_image = folder.join("cover.png");
        fs::write(&not_an_image, b"not an image").expect("write the file");
        let path = not_an_image.display().to_string();
        let Ok(AgentCommand::Change(change)) =
            parse(&["artwork", "--tracks", "1", "--file", &path])
        else {
            panic!("an artwork command");
        };

        let report = change.prepare(io::empty()).expect_err("refused");

        assert_eq!(report.status, ExitStatus::InvalidInput);
        assert_eq!(report.output["error"]["code"], json!("invalid_image"));
        fs::remove_dir_all(folder).expect("cleanup");
    }

    #[test]
    fn the_undo_folder_is_named_after_its_database() {
        assert_eq!(
            undo_folder(Path::new("/data/sustain/library.sqlite")),
            PathBuf::from("/data/sustain/library.sqlite-agent-undo")
        );
    }

    #[test]
    fn the_help_tells_the_contract_before_the_commands() {
        let text = help(&Locations {
            database: Path::new("/data/library.sqlite"),
            settings: Path::new("/config/settings.toml"),
            library_folder: Some(Path::new("/music")),
        });
        let contract = text.find("source of truth").expect("the contract");
        let commands = text.find("COMMANDS").expect("the commands");
        assert!(contract < commands);
        assert!(text.contains("sqlite3 \"file:/data/library.sqlite?mode=ro\""));
        assert!(text.contains("NEVER write to the database"));
        assert!(text.contains("sustain agent close"));
        assert!(text.contains("Library folder:  /music"));
    }

    #[test]
    fn the_schema_lists_every_field() {
        let schema = schema();
        assert_eq!(schema.status, ExitStatus::Success);
        assert_eq!(
            schema.output["fields"].as_array().map(Vec::len),
            Some(Field::ALL.len())
        );
    }
}
