//! The command-line verbs every Axon CLI shares.
//!
//! A platform binary supplies what only it knows, which is how to reach its daemon and how its
//! daemon is registered. Argument parsing, what is printed, and exit codes live here, so a verb
//! means the same thing on macOS, Windows and Linux.

pub mod args;
pub mod forward;
pub mod status;

use axon_core::exit_code;
use std::io::{self, Write};

/// Why a command did not succeed: what to tell the user, and the exit code that classifies it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub code: i32,
    pub message: String,
}

impl Failure {
    /// The command was used wrongly.
    pub fn usage(message: impl Into<String>) -> Self {
        Self {
            code: exit_code::USAGE,
            message: message.into(),
        }
    }

    /// The command was used correctly and could not be completed.
    pub fn failed(message: impl Into<String>) -> Self {
        Self {
            code: exit_code::FAILURE,
            message: message.into(),
        }
    }
}

/// What a command prints to stdout, and the exit code that goes with it. The daemon's answer is
/// printed even when it reports a failure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Answer {
    pub text: String,
    pub code: i32,
}

impl From<String> for Answer {
    fn from(text: String) -> Self {
        Self {
            text,
            code: exit_code::SUCCESS,
        }
    }
}

/// Prints a command's outcome and returns the process's exit code.
pub fn report(program: &str, outcome: Result<impl Into<Answer>, Failure>) -> i32 {
    match outcome.map(Into::into) {
        Ok(answer) => match print(&answer.text) {
            exit_code::SUCCESS => answer.code,
            unprinted => unprinted,
        },
        Err(failure) => {
            eprintln!("{program}: {}", failure.message);
            failure.code
        }
    }
}

/// Writes a line to stdout. A reader that has gone away, as in `axon look | head`, ends the command
/// quietly, where `println!` would panic.
pub fn print(output: &str) -> i32 {
    let mut stdout = io::stdout().lock();
    match writeln!(stdout, "{output}").and_then(|()| stdout.flush()) {
        Ok(()) => exit_code::SUCCESS,
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => exit_code::SUCCESS,
        Err(error) => {
            eprintln!("could not write output: {error}");
            exit_code::FAILURE
        }
    }
}
