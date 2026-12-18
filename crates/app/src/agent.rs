// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! `sustain agent ...` (#506): runs the agent command line on the located
//! library, without the UI, and exits with its status.
//!
//! The commands that change the library take its instance locks as the
//! window does, so they never run beside a Sustain open on it; `close`
//! asks that Sustain to quit and waits until its lock is free.

use std::io;
use std::path::Path;
use std::process;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use sustain_agent_cli::{
    AgentCommand, Closing, ExitStatus, LibraryChange, Locations, Report, sustain_running,
};
use sustain_settings::SettingsStore;

use crate::GTK_APPLICATION_ID;
use crate::instance_lock::{self, AcquireOutcome, InstanceLock};
use crate::storage_layout::StorageLayout;

/// How long `close` waits for Sustain to quit once it took the request:
/// long enough for it to finish writing what it was writing.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(60);

/// How often `close` looks whether Sustain has quit.
const CLOSE_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// Run the agent command line `arguments` on the library `layout` locates,
/// print what it says, and exit with its status.
pub(crate) fn run(arguments: &[String], layout: &StorageLayout) -> ! {
    let report = match AgentCommand::parse(arguments) {
        Ok(AgentCommand::Help) => {
            print!("{}", help(layout));
            process::exit(0);
        }
        Ok(AgentCommand::Schema) => sustain_agent_cli::schema(),
        Ok(AgentCommand::Close) => close(layout),
        Ok(AgentCommand::Change(change)) => change_library(change, layout),
        Err(report) => report,
    };
    println!("{}", report.text());
    process::exit(report.exit_code());
}

fn help(layout: &StorageLayout) -> String {
    let library_folder = sustain_settings::TomlSettingsStore::new(&layout.settings)
        .load_settings()
        .ok()
        .and_then(|settings| settings.library.path);
    sustain_agent_cli::help(&Locations {
        database: &layout.database,
        settings: &layout.settings,
        library_folder: library_folder.as_deref(),
    })
}

/// The library's instance locks, or the report of why they were not taken.
fn lock(layout: &StorageLayout) -> Result<InstanceLock, Report> {
    match instance_lock::acquire(layout) {
        AcquireOutcome::Acquired(lock) => Ok(lock),
        AcquireOutcome::Held { part, lock_path } => Err(sustain_running(&format!(
            "it holds the {part}, locked at {}",
            lock_path.display()
        ))),
        AcquireOutcome::Failed { lock_path, error } => Err(lock_failed(&lock_path, &error)),
    }
}

fn lock_failed(lock_path: &Path, error: &io::Error) -> Report {
    Report::error(
        ExitStatus::Failure,
        "lock_failed",
        format!(
            "The library's lock at {} could not be taken ({error}); nothing was changed.",
            lock_path.display()
        ),
    )
}

fn change_library(change: LibraryChange, layout: &StorageLayout) -> Report {
    // The input is read and checked before the library is opened, so a
    // wrong line is told without waiting for, or needing, a closed Sustain.
    let prepared = match change.prepare(io::stdin().lock()) {
        Ok(prepared) => prepared,
        Err(report) => return report,
    };
    let _lock = match lock(layout) {
        Ok(lock) => lock,
        Err(report) => return report,
    };
    let mut runtime = match open_library(layout) {
        Ok(runtime) => runtime,
        Err(report) => return report,
    };
    prepared.run(
        &mut runtime,
        &sustain_agent_cli::undo_folder(&layout.database),
    )
}

/// The runtime on the library, its tracks loaded, as `--force-backfill`
/// opens it: no playback, no network, no background work, and tag writes
/// made as each command runs.
fn open_library(layout: &StorageLayout) -> Result<sustain_app_runtime::ApplicationRuntime, Report> {
    let unavailable =
        |message: String| Report::error(ExitStatus::Failure, "library_unavailable", message);
    let mut runtime = sustain_app_runtime::ApplicationRuntime::with_settings_store(Box::new(
        sustain_settings::TomlSettingsStore::new(&layout.settings),
    ))
    .map_err(|error| {
        unavailable(format!(
            "The settings at {} could not be loaded ({error:?}).",
            layout.settings.display()
        ))
    })?;
    let store =
        sustain_library_store::SqliteLibraryStore::open(&layout.database, &layout.cache_dir)
            .map_err(|error| {
                unavailable(format!(
                    "The library database at {} could not be opened ({error:?}).",
                    layout.database.display()
                ))
            })?;
    runtime
        .set_library_services(
            Arc::new(store),
            Arc::new(sustain_metadata::LoftyMetadataService),
        )
        .map_err(|error| unavailable(format!("The library could not be loaded ({error:?}).")))?;
    Ok(runtime)
}

/// Ask the Sustain open on the library to quit, and wait until its lock
/// is free.
fn close(layout: &StorageLayout) -> Report {
    match instance_lock::acquire(layout) {
        AcquireOutcome::Acquired(_free) => return Closing::NotOpen.report(),
        AcquireOutcome::Failed { lock_path, error } => return lock_failed(&lock_path, &error),
        AcquireOutcome::Held { .. } => {}
    }
    match sustain_ui_gtk::request_quit(GTK_APPLICATION_ID) {
        sustain_ui_gtk::QuitRequest::Sent => {}
        sustain_ui_gtk::QuitRequest::NoWindow => return Closing::NoWindow.report(),
        sustain_ui_gtk::QuitRequest::Failed(error) => {
            return Closing::RequestFailed(error.to_string()).report();
        }
    }
    let deadline = Instant::now() + CLOSE_TIMEOUT;
    loop {
        match instance_lock::acquire(layout) {
            AcquireOutcome::Acquired(_free) => return Closing::Closed.report(),
            AcquireOutcome::Failed { lock_path, error } => return lock_failed(&lock_path, &error),
            AcquireOutcome::Held { .. } if Instant::now() >= deadline => {
                return Closing::StillOpen.report();
            }
            AcquireOutcome::Held { .. } => thread::sleep(CLOSE_POLL_INTERVAL),
        }
    }
}
