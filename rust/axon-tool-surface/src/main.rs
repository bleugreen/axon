//! Writes the artifact rendered from the tool surface to a file. `scripts/check-tool-surface` points
//! it at a temporary one and compares.

use std::process::ExitCode;
use std::{env, fs};

fn main() -> ExitCode {
    let mut arguments = env::args_os().skip(1);
    let (Some(output), None) = (arguments.next(), arguments.next()) else {
        eprintln!("usage: axon-tool-surface <output-file>");
        return ExitCode::from(2);
    };
    match fs::write(output, axon_tool_surface::render_artifact()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("axon-tool-surface: {error}");
            ExitCode::FAILURE
        }
    }
}
