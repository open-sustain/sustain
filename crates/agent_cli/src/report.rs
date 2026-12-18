// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! What a command tells the agent: one JSON object on standard output,
//! and an exit status.

use std::collections::BTreeSet;

use serde_json::{Value as Json, json};
use sustain_app_runtime::{ApplicationRuntimeError, TrackId};

/// How a command ended, as its exit status says it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExitStatus {
    /// Everything asked for is done, or was already.
    Success = 0,
    /// The command could not run.
    Failure = 1,
    /// The command line or the input is wrong; nothing was changed.
    InvalidInput = 2,
    /// Sustain is open on this library; nothing was changed.
    SustainRunning = 3,
    /// The command ran, but some of the changes were refused or failed;
    /// the output names them.
    Incomplete = 4,
}

/// A command's output and exit status.
#[derive(Debug)]
pub struct Report {
    pub output: Json,
    pub status: ExitStatus,
}

/// What a command that changes the library did, before the file tags it
/// wrote are told.
#[derive(Debug)]
pub(crate) struct Ran {
    pub(crate) output: Json,
    pub(crate) status: ExitStatus,
    /// The tracks whose file tags the command had written.
    pub(crate) retagged: BTreeSet<TrackId>,
}

impl Ran {
    /// A run that did all it was asked unless `incomplete`.
    pub(crate) fn new(output: Json, incomplete: bool, retagged: BTreeSet<TrackId>) -> Self {
        Self {
            output,
            status: if incomplete {
                ExitStatus::Incomplete
            } else {
                ExitStatus::Success
            },
            retagged,
        }
    }
}

impl Report {
    /// A command that did all it was asked, and says so in `output`.
    pub(crate) fn success(mut output: Json) -> Self {
        output["ok"] = Json::Bool(true);
        Self {
            output,
            status: ExitStatus::Success,
        }
    }

    /// A command that did not run: `code` names why for a program,
    /// `message` for a reader.
    pub fn error(status: ExitStatus, code: &str, message: impl Into<String>) -> Self {
        Self {
            output: json!({
                "ok": false,
                "error": { "code": code, "message": message.into() },
            }),
            status,
        }
    }

    /// The output, as the command prints it.
    pub fn text(&self) -> String {
        format!("{:#}", self.output)
    }

    /// The exit status, as the process exits with it.
    pub const fn exit_code(&self) -> i32 {
        self.status as i32
    }

    /// Input that cannot be used, each problem at its line.
    pub(crate) fn invalid_input(problems: &[InputProblem]) -> Self {
        let mut report = Self::error(
            ExitStatus::InvalidInput,
            "invalid_input",
            "The input has problems; nothing was changed.",
        );
        report.output["error"]["problems"] = problems.iter().map(InputProblem::to_json).collect();
        report
    }
}

/// Something wrong in the input, found before anything changed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct InputProblem {
    /// The line of the input, counted from 1; `None` for the command line.
    pub(crate) line: Option<usize>,
    pub(crate) message: String,
}

impl InputProblem {
    pub(crate) fn at(line: usize, message: impl Into<String>) -> Self {
        Self {
            line: Some(line),
            message: message.into(),
        }
    }

    fn to_json(&self) -> Json {
        json!({ "line": self.line, "message": self.message })
    }
}

/// The name of a runtime error, for the agent to read.
pub(crate) fn error_name(error: &ApplicationRuntimeError) -> String {
    format!("{error:?}")
}
