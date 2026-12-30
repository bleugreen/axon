//! `axon` on macOS: the command users run, at `Axon.app/Contents/Resources/bin/axon`.
//!
//! It is a client of the daemon and calls no Accessibility, screen-capture or Apple-event API, so
//! running it from a terminal makes neither itself nor the terminal a privacy subject.

#[cfg(target_os = "macos")]
mod macos;

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("axon runs only on macOS; use axon-linux or axon-win here");
    std::process::exit(1);
}

#[cfg(target_os = "macos")]
fn main() {
    std::process::exit(macos::main());
}
