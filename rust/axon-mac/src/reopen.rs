//! The daemon's answer to an open of its own bundle while it runs.
//!
//! The launchd daemon is `Axon.app`'s main executable, so LaunchServices treats it as that app's
//! running instance once it is checked in. An open of the bundle (Finder, Spotlight, `open`) then
//! starts no new process: LaunchServices sends the running instance an open-application or
//! reopen-application Apple event instead. The daemon answers it exactly as an opened, unsupervised
//! launch would, through the same [`launcher::opened`] decision: in Axon's own bundle it runs the
//! bundled CLI's `start`, which brings a quit menu back and leaves a running one alone, and in any
//! other bundle it refuses into `open.log`.
//!
//! Order is the whole contract here. The daemon checks in with LaunchServices first, and only then
//! creates its Apple event port, because a port created before the check-in is never published
//! and every open then fails with -600 (see `apple_events::system::used`). Checking in at startup
//! also means every managed daemon is registered from its first moment, so every open of the
//! installed app while a daemon runs takes this route; the launcher route in `main.rs` applies only
//! when no daemon is running.

use crate::{
    apple_events::{
        Code,
        system::{self as ae, AEDesc},
    },
    launcher::{self, Entry},
};
use std::sync::atomic::{AtomicBool, Ordering};

const CORE_EVENT_CLASS: Code = Code::of(b"aevt");
const OPEN_APPLICATION: Code = Code::of(b"oapp");
const REOPEN_APPLICATION: Code = Code::of(b"rapp");

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn GetCurrentProcess(process: *mut [u32; 2]) -> i16;
}

/// Checks the daemon in with LaunchServices, then answers open and reopen events for the rest of
/// the process's life. Call once, before anything else in the process uses Apple events.
pub(crate) fn listen() {
    if ae::used() {
        eprintln!(
            "axon-mac: an Apple event call ran before the LaunchServices check-in, so opening \
             the app will fail with -600"
        );
        debug_assert!(false, "reopen::listen must run before any Apple event call");
    }
    // The Process Manager's GetCurrentProcess is deprecated, but it is the call measured to check
    // a process in as its bundle's UIElement application without touching its type or activation;
    // the daemon would otherwise check in only lazily, at its first screen capture, by which time
    // a consent poll or browser verb has usually created the Apple event port.
    let mut process = [0u32; 2];
    let status = unsafe { GetCurrentProcess(&raw mut process) };
    if status != 0 {
        eprintln!("axon-mac: LaunchServices check-in failed: {status}");
    }
    for id in [OPEN_APPLICATION, REOPEN_APPLICATION] {
        let status = ae::install_handler(CORE_EVENT_CLASS, id, answer);
        if status != 0 {
            eprintln!("axon-mac: could not install the {id:?} handler: {status}");
        }
    }
    let port = ae::registered_port();
    if let Err(error) = std::thread::Builder::new()
        .name("apple-events".into())
        .spawn(move || ae::receive_events(port))
    {
        eprintln!("axon-mac: could not start the Apple event receiver: {error}");
    }
}

/// Answers `oapp` and `rapp` alike. Always `noErr`: `open` waits for this reply, and a refusal or
/// a failed start belongs in `open.log`, as it does on the launcher route, not in a dialog.
extern "C" fn answer(_event: *const AEDesc, _reply: *mut AEDesc, _id: isize) -> i16 {
    let executable = std::env::current_exe()
        .and_then(std::fs::canonicalize)
        .unwrap_or_default();
    match launcher::opened(&executable, launcher::bundle_identifier) {
        Entry::Launch { bundle, cli } => start(&bundle, &cli),
        Entry::Refuse { bundle, identifier } => {
            launcher::log_open(&launcher::refusal(&bundle, identifier.as_deref()));
        }
        _ => {}
    }
    0
}

/// Held while a `start` this daemon ran is still running.
static STARTING: Exclusive = Exclusive::new();

/// Runs `<cli> start` without waiting for it. A first open delivers `oapp` and `rapp` in one
/// message, and a person may double-click while `open` is still being answered, so an event that
/// arrives while an earlier `start` runs is already answered by it.
fn start(bundle: &std::path::Path, cli: &std::path::Path) {
    let Some(held) = STARTING.try_hold() else {
        return;
    };
    let child = std::process::Command::new(cli)
        .arg("start")
        // `start` is the unsupervised CLI acting on the registration, not a daemon launch.
        .env_remove(launcher::LAUNCHD_MANAGED_KEY)
        .stdin(std::process::Stdio::null())
        .spawn();
    match child {
        Ok(mut child) => {
            let (bundle, cli) = (bundle.to_path_buf(), cli.to_path_buf());
            std::thread::spawn(move || {
                let _held = held;
                match child.wait() {
                    Ok(status) if status.success() => {}
                    Ok(status) => launcher::log_open(&format!(
                        "{} start for {} exited with {status}",
                        cli.display(),
                        bundle.display()
                    )),
                    Err(error) => launcher::log_open(&format!(
                        "could not wait for {} start: {error}",
                        cli.display()
                    )),
                }
            });
        }
        Err(error) => {
            launcher::log_open(&format!("could not run {} start: {error}", cli.display()));
        }
    }
}

/// A flag at most one holder has at a time, released when the holder is dropped.
struct Exclusive(AtomicBool);

struct Held(&'static AtomicBool);

impl Exclusive {
    const fn new() -> Self {
        Self(AtomicBool::new(false))
    }

    fn try_hold(&'static self) -> Option<Held> {
        // Lazily: a `Held` built for a refused attempt would release the flag when dropped.
        (!self.0.swap(true, Ordering::AcqRel)).then(|| Held(&self.0))
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_event_during_a_running_start_starts_nothing_more() {
        static FLAG: Exclusive = Exclusive::new();
        let first = FLAG.try_hold();
        assert!(first.is_some());
        assert!(
            FLAG.try_hold().is_none(),
            "oapp and rapp in one message start twice"
        );
        assert!(
            FLAG.try_hold().is_none(),
            "a refused attempt released the hold, so a third event starts again"
        );
        drop(first);
        assert!(
            FLAG.try_hold().is_some(),
            "a finished start must not block the next open"
        );
    }
}
