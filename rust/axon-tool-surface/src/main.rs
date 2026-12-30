//! Writes every file generated from the tool surface beneath a directory laid out like the
//! repository. `scripts/check-tool-surface` points it at a scratch directory and compares.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::{env, fs, io};

fn main() -> ExitCode {
    let mut arguments = env::args_os().skip(1);
    let (Some(root), None) = (arguments.next(), arguments.next()) else {
        eprintln!("usage: axon-tool-surface <output-root>");
        return ExitCode::from(2);
    };
    match write_all(&PathBuf::from(root)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("axon-tool-surface: {error}");
            ExitCode::FAILURE
        }
    }
}

fn write_all(root: &Path) -> io::Result<()> {
    for (path, contents) in [
        (
            "schema/tool-surface-v1.json",
            axon_tool_surface::render_artifact(),
        ),
        (
            "Sources/AxonCLI/ToolUsage.generated.swift",
            axon_tool_surface::render_swift_usage(),
        ),
    ] {
        let path = root.join(path);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, contents)?;
    }
    Ok(())
}
