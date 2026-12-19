// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! `sustain agent` on a real library: a SQLite database and audio files on
//! disk, changed through the commands as the binary runs them.

#![allow(clippy::panic, reason = "test failures use panic! to report context")]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value as Json, json};
use sustain_agent_cli::{AgentCommand, ExitStatus, Report};
use sustain_app_runtime::{
    ApplicationCommand, ApplicationRuntime, MetadataService, TrackId, UserSettings,
};
use sustain_library_store::SqliteLibraryStore;
use sustain_metadata::LoftyMetadataService;
use sustain_settings::InMemorySettingsStore;

/// A library in a folder of its own, removed when the test ends.
struct Library {
    folder: PathBuf,
    runtime: ApplicationRuntime,
}

impl Library {
    /// A library holding a copy of each `(file name, test file)`.
    fn with_files(files: &[(&str, &str)]) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let folder = std::env::temp_dir().join(format!(
            "sustain-agent-cli-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let music = folder.join("music");
        std::fs::create_dir_all(&music).expect("create the library folder");
        for (name, test_file) in files {
            std::fs::copy(test_file_path(test_file), music.join(name)).expect("copy a test file");
        }
        let mut runtime = ApplicationRuntime::with_settings_store(Box::new(
            InMemorySettingsStore::new(UserSettings::with_library_path(Some(music.clone()))),
        ))
        .expect("settings load");
        let store = SqliteLibraryStore::open(folder.join("library.sqlite"), folder.join("cache"))
            .expect("open the database");
        runtime
            .set_library_services(Arc::new(store), Arc::new(LoftyMetadataService))
            .expect("library services");
        runtime
            .handle_command(ApplicationCommand::ScanLibrary {
                library_path: music,
            })
            .expect("scan the library");
        Self { folder, runtime }
    }

    fn music(&self) -> PathBuf {
        self.folder.join("music")
    }

    fn undo_folder(&self) -> PathBuf {
        self.folder.join("undo")
    }

    /// The id of the track at `name`.
    fn track(&self, name: &str) -> TrackId {
        self.runtime
            .library_tracks()
            .iter()
            .find(|track| track.location.relative_path.as_path() == Path::new(name))
            .unwrap_or_else(|| panic!("no track at {name}"))
            .id
    }

    /// Run `sustain agent <arguments>` with `input` on standard input.
    fn agent(&mut self, arguments: &[&str], input: &str) -> Report {
        let arguments: Vec<String> = arguments
            .iter()
            .map(|&argument| argument.to_owned())
            .collect();
        let change = match AgentCommand::parse(&arguments) {
            Ok(AgentCommand::Change(change)) => change,
            other => panic!("{arguments:?} is no change: {other:?}"),
        };
        let undo_folder = self.undo_folder();
        match change.prepare(input.as_bytes()) {
            Ok(prepared) => prepared.run(&mut self.runtime, &undo_folder),
            Err(report) => report,
        }
    }

    /// The tags the file at `name` holds.
    fn file_title(&self, name: &str) -> Option<String> {
        LoftyMetadataService
            .read_persisted_tags(&self.music().join(name))
            .expect("read the file's tags")
            .metadata
            .title
    }
}

impl Drop for Library {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

fn test_file_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join(name)
}

const OGG: &str = "metadata/testdata/sine.ogg";
const FLAC: &str = "analysis/testdata/sine.flac";

fn edit_line(id: TrackId, expect: Json, set: Json) -> String {
    json!({ "id": id.get(), "expect": expect, "set": set }).to_string()
}

#[test]
fn an_edit_changes_the_library_and_the_file_tags_and_saves_what_undoes_it() {
    let mut library = Library::with_files(&[("sine.ogg", OGG)]);
    let id = library.track("sine.ogg");
    let title = library
        .runtime
        .library_track(id)
        .expect("the track")
        .metadata
        .title
        .clone();
    let input = edit_line(
        id,
        json!({ "title": title, "genre": null, "play_count": 0 }),
        json!({ "title": "Sine (Dub Mix)", "genre": "Techno", "play_count": 12 }),
    );

    let report = library.agent(&["edit"], &input);

    assert_eq!(report.status, ExitStatus::Success, "{}", report.text());
    assert_eq!(report.output["applied"], json!(1));
    let track = library.runtime.library_track(id).expect("the track");
    assert_eq!(track.metadata.title.as_deref(), Some("Sine (Dub Mix)"));
    assert_eq!(track.metadata.genre.as_deref(), Some("Techno"));
    assert_eq!(track.statistics.play_count, 12);
    assert_eq!(
        library.file_title("sine.ogg").as_deref(),
        Some("Sine (Dub Mix)")
    );
    assert_eq!(report.output["tag_writes"]["failed"], json!([]));

    // Running the same lines again finds them done.
    let again = library.agent(&["edit"], &input);
    assert_eq!(again.status, ExitStatus::Success, "{}", again.text());
    assert_eq!(again.output["applied"], json!(0));
    assert_eq!(again.output["already_applied"], json!(1));
    assert_eq!(again.output["undo_file"], Json::Null);

    // The undo file restores what the run changed.
    let undo_file = report.output["undo_file"]
        .as_str()
        .expect("the run names its undo file")
        .to_owned();
    assert!(Path::new(&undo_file).starts_with(library.undo_folder()));
    let undone = library.agent(&["edit", "--file", &undo_file], "");
    assert_eq!(undone.status, ExitStatus::Success, "{}", undone.text());
    let track = library.runtime.library_track(id).expect("the track");
    assert_eq!(track.metadata.title, title);
    assert_eq!(track.metadata.genre, None);
    assert_eq!(track.statistics.play_count, 0);
    assert_eq!(library.file_title("sine.ogg"), title);
}

#[test]
fn an_edit_read_before_the_track_changed_is_refused_and_changes_nothing_of_its_line() {
    let mut library = Library::with_files(&[("sine.ogg", OGG)]);
    let id = library.track("sine.ogg");
    let input = edit_line(
        id,
        json!({ "genre": "House", "year": null }),
        json!({ "genre": "Deep House", "year": 1999 }),
    );

    let report = library.agent(&["edit"], &input);

    assert_eq!(report.status, ExitStatus::Incomplete, "{}", report.text());
    assert_eq!(report.output["applied"], json!(0));
    let refused = &report.output["refused"][0];
    assert_eq!(refused["reason"], json!("changed_since_read"));
    assert_eq!(
        refused["fields"],
        json!([{ "field": "genre", "expected": "House", "current": null }])
    );
    let track = library.runtime.library_track(id).expect("the track");
    assert_eq!(track.metadata.year, None);
}

#[test]
fn a_dry_run_says_what_would_change_and_changes_nothing() {
    let mut library = Library::with_files(&[("sine.ogg", OGG)]);
    let id = library.track("sine.ogg");
    let input = edit_line(id, json!({ "rating": 0 }), json!({ "rating": 4 }));

    let report = library.agent(&["edit", "--dry-run"], &input);

    assert_eq!(report.status, ExitStatus::Success, "{}", report.text());
    assert_eq!(report.output["to_apply"], json!(1));
    assert_eq!(
        report.output["changes"],
        json!([{ "line": 1, "id": id.get(), "field": "rating", "before": 0, "after": 4 }])
    );
    assert_eq!(
        library
            .runtime
            .library_track(id)
            .expect("the track")
            .rating
            .stars(),
        0
    );
    assert!(!library.undo_folder().exists());
}

#[test]
fn input_naming_a_track_the_library_does_not_hold_changes_nothing() {
    let mut library = Library::with_files(&[("sine.ogg", OGG)]);
    let id = library.track("sine.ogg");
    let input = [
        edit_line(id, json!({ "genre": null }), json!({ "genre": "Techno" })),
        edit_line(
            TrackId::new(9_999).expect("an id"),
            json!({ "genre": null }),
            json!({ "genre": "Techno" }),
        ),
    ]
    .join("\n");

    let report = library.agent(&["edit"], &input);

    assert_eq!(report.status, ExitStatus::InvalidInput, "{}", report.text());
    assert_eq!(
        report.output["error"]["problems"],
        json!([{ "line": 2, "message": "no track has id 9999" }])
    );
    assert_eq!(
        library
            .runtime
            .library_track(id)
            .expect("the track")
            .metadata
            .genre,
        None
    );
}

#[test]
fn a_merge_keeps_one_track_and_deletes_the_other_file() {
    let mut library = Library::with_files(&[("a.flac", FLAC), ("b.flac", FLAC)]);
    let (kept, removed) = (library.track("a.flac"), library.track("b.flac"));
    let input = json!({ "tracks": [kept.get(), removed.get()], "audio": kept.get() }).to_string();

    let dry_run = library.agent(&["merge", "--dry-run"], &input);
    assert_eq!(dry_run.status, ExitStatus::Success, "{}", dry_run.text());
    assert_eq!(dry_run.output["to_merge"][0]["kept"], json!(kept.get()));
    assert!(library.music().join("b.flac").exists());

    let report = library.agent(&["merge"], &input);

    assert_eq!(report.status, ExitStatus::Success, "{}", report.text());
    assert_eq!(
        report.output["merged"][0]["removed"],
        json!([removed.get()])
    );
    assert!(library.runtime.library_track(kept).is_some());
    assert!(library.runtime.library_track(removed).is_none());
    assert!(library.music().join("a.flac").exists());
    assert!(!library.music().join("b.flac").exists());
}

#[test]
fn playlist_lines_create_folders_and_playlists_and_say_their_ids() {
    let mut library = Library::with_files(&[("a.flac", FLAC), ("sine.ogg", OGG)]);
    let (flac, ogg) = (library.track("a.flac"), library.track("sine.ogg"));
    let input = json!({
        "folder": "Imported",
        "items": [{ "playlist": "Sines", "tracks": [flac.get(), ogg.get()] }],
    })
    .to_string();

    let report = library.agent(&["playlist"], &input);

    assert_eq!(report.status, ExitStatus::Success, "{}", report.text());
    let created = report.output["created"].as_array().expect("created items");
    assert_eq!(created.len(), 2);
    assert_eq!(created[1]["path"], json!(["Imported"]));
    let playlist_id = created[1]["id"].as_i64().expect("the playlist's id");
    let playlist = library
        .runtime
        .playlists()
        .iter()
        .find(|playlist| playlist.id.get() == playlist_id)
        .expect("the playlist");
    assert_eq!(playlist.name, "Sines");
    assert_eq!(
        playlist.parent_folder_id.map(|folder| folder.get()),
        created[0]["id"].as_i64()
    );
    let entries: Vec<TrackId> = playlist
        .entries
        .iter()
        .map(|entry| entry.track_id)
        .collect();
    assert_eq!(entries, vec![flac, ogg]);

    let added = library.agent(
        &["playlist"],
        &json!({ "playlist_id": playlist_id, "add_tracks": [ogg.get()] }).to_string(),
    );
    assert_eq!(added.status, ExitStatus::Success, "{}", added.text());
}

#[test]
fn artwork_is_embedded_in_the_files_of_the_tracks() {
    let mut library = Library::with_files(&[("a.flac", FLAC)]);
    let id = library.track("a.flac");
    let image = library.folder.join("cover.png");
    image::RgbImage::from_pixel(64, 64, image::Rgb([200, 30, 30]))
        .save(&image)
        .expect("write the cover");
    let tracks = id.get().to_string();

    let report = library.agent(
        &[
            "artwork",
            "--tracks",
            &tracks,
            "--file",
            &image.display().to_string(),
        ],
        "",
    );

    assert_eq!(report.status, ExitStatus::Success, "{}", report.text());
    assert_eq!(report.output["changed"], json!([id.get()]));
    assert!(
        LoftyMetadataService
            .read_artwork(&library.music().join("a.flac"))
            .expect("read the artwork")
            .is_some()
    );
}

#[test]
fn a_replacement_dry_run_compares_the_two_files_and_changes_nothing() {
    let mut library = Library::with_files(&[("a.flac", FLAC)]);
    let id = library.track("a.flac");
    let new_copy = library.folder.join("new.ogg");
    std::fs::copy(test_file_path(OGG), &new_copy).expect("stage the new copy");
    let input = json!({
        "id": id.get(),
        "audio": new_copy.display().to_string(),
        "expect": { "relative_path": "a.flac" },
    })
    .to_string();

    let report = library.agent(&["replace-audio", "--dry-run"], &input);

    assert_eq!(report.status, ExitStatus::Success, "{}", report.text());
    let planned = &report.output["to_replace"][0];
    assert_eq!(planned["id"], json!(id.get()));
    assert_eq!(planned["current"]["format"], json!("flac"));
    assert_eq!(planned["replacement"]["format"], json!("ogg"));
    assert!(planned["replacement"]["duration_ms"].is_i64());
    assert!(planned["duration_difference_ms"].is_i64());
    let track = library.runtime.library_track(id).expect("the track");
    assert_eq!(track.location.relative_path.as_path(), Path::new("a.flac"));
    assert!(library.music().join("a.flac").exists());
    assert!(new_copy.exists());
}

#[test]
fn a_replacement_read_elsewhere_or_with_a_file_that_is_no_new_audio_is_refused() {
    let mut library = Library::with_files(&[("a.flac", FLAC), ("b.flac", FLAC)]);
    let (a, b) = (library.track("a.flac"), library.track("b.flac"));
    let new_copy = library.folder.join("new.ogg");
    std::fs::copy(test_file_path(OGG), &new_copy).expect("stage the new copy");
    let not_audio = library.folder.join("notes.mp3");
    std::fs::write(&not_audio, "not audio").expect("write a file that is not audio");
    let other_track = library.music().join("a.flac");
    let input = [
        json!({
            "id": a.get(),
            "audio": new_copy.display().to_string(),
            "expect": { "relative_path": "elsewhere/a.flac" },
        }),
        json!({
            "id": b.get(),
            "audio": not_audio.display().to_string(),
            "expect": { "relative_path": "b.flac" },
        }),
    ]
    .map(|line| line.to_string())
    .join("\n");

    let report = library.agent(&["replace-audio"], &input);

    assert_eq!(report.status, ExitStatus::Incomplete, "{}", report.text());
    let refused = report.output["refused"].as_array().expect("refused lines");
    assert_eq!(refused[0]["reason"], json!("track_changed"));
    assert_eq!(refused[0]["detail"]["relative_path"], json!("a.flac"));
    assert_eq!(refused[1]["reason"], json!("not_audio"));
    assert_eq!(report.output["replaced"], json!([]));

    let report = library.agent(
        &["replace-audio"],
        &json!({
            "id": b.get(),
            "audio": other_track.display().to_string(),
            "expect": { "relative_path": "b.flac" },
        })
        .to_string(),
    );

    assert_eq!(report.status, ExitStatus::Incomplete, "{}", report.text());
    assert_eq!(
        report.output["refused"][0]["reason"],
        json!("audio_is_a_track")
    );
    assert_eq!(
        report.output["refused"][0]["detail"]["track"],
        json!(a.get())
    );
    assert!(library.music().join("a.flac").exists());
    assert!(library.music().join("b.flac").exists());
}

#[test]
fn adding_a_folder_says_the_files_it_would_add_then_the_tracks_it_made() {
    let mut library = Library::with_files(&[("a.flac", FLAC)]);
    let bought = library.music().join("Bought");
    std::fs::create_dir_all(&bought).expect("create the new folder");
    std::fs::copy(test_file_path(OGG), bought.join("sine.ogg")).expect("copy the new file");
    let outside = library.folder.join("outside.flac");
    std::fs::copy(test_file_path(FLAC), &outside).expect("copy a file outside the library");
    let input = [&bought, &outside]
        .map(|path| json!({ "path": path.display().to_string() }).to_string())
        .join("\n");

    let dry_run = library.agent(&["add", "--dry-run"], &input);

    assert_eq!(dry_run.status, ExitStatus::Success, "{}", dry_run.text());
    assert_eq!(dry_run.output["found"].as_array().map(Vec::len), Some(2));
    assert_eq!(library.runtime.library_tracks().len(), 1);

    let report = library.agent(&["add"], &input);

    // A library that references its files cannot point outside its folder.
    assert_eq!(report.status, ExitStatus::Incomplete, "{}", report.text());
    assert_eq!(
        report.output["failed"][0]["reason"],
        json!("OutsideLibraryFolder")
    );
    let added = &report.output["added"][0];
    assert_eq!(added["relative_path"], json!("Bought/sine.ogg"));
    let id = TrackId::new(added["id"].as_i64().expect("the new track's id")).expect("an id");
    assert_eq!(library.track("Bought/sine.ogg"), id);

    let again = library.agent(
        &["add"],
        &json!({ "path": bought.display().to_string() }).to_string(),
    );
    assert_eq!(again.status, ExitStatus::Success, "{}", again.text());
    assert_eq!(again.output["added"], json!([]));
    assert_eq!(again.output["already_in_library"], json!(1));
}

#[test]
fn adding_a_path_where_nothing_is_changes_nothing() {
    let mut library = Library::with_files(&[("a.flac", FLAC)]);
    let missing = library.folder.join("missing");

    let report = library.agent(
        &["add"],
        &json!({ "path": missing.display().to_string() }).to_string(),
    );

    assert_eq!(report.status, ExitStatus::InvalidInput, "{}", report.text());
    assert_eq!(library.runtime.library_tracks().len(), 1);
}
