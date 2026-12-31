//! `start`, `setup` and `daemon`: registering the Axon.app around this CLI and keeping it running.
//!
//! The daemon and its menu are installed, restarted and removed together. A daemon without its menu has
//! no visible presence, and a menu without its daemon shows only an error.
//!
//! An update ends here too. The menu of the release being replaced starts `dev.axon.updater`, which
//! runs this release's `axon daemon install`, so what `install` does decides whether an updating user
//! keeps a working daemon under the identity their permissions are recorded against. Releases up to
//! 0.5.0 place this one in a folder named for its version, and `install` moves it out of there.

use super::{
    ACCESSIBILITY, BUNDLE_IDENTIFIER, Socket, axon_main_executable, enclosing_app, home,
    is_executable_file,
    launchd::{DAEMON_LABEL, Job, Jobs, MANAGED_KEY, MENU_LABEL, UPDATER_LABEL},
    orphans, placement, replace_process, resolved_executable,
    update::Brew,
    version_of,
};
use axon_cli::{Failure, print};
use axon_core::lifecycle::ephemeral_path_warning;
use serde_json::Value;
use std::{
    env, fs, io,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

pub(super) const CLI: &str = "Contents/Resources/bin/axon";
const READY_TIMEOUT: Duration = Duration::from_secs(30);
const POLL: Duration = Duration::from_millis(50);

pub(super) fn run(
    verb: Option<&str>,
    arguments: &[String],
    socket: &Socket,
) -> Result<(), Failure> {
    let lifecycle = Lifecycle {
        socket,
        jobs: &Jobs::installed(),
        cli: resolved_executable()?,
        home: home(),
        brew: Brew::locate(),
        hand_over: &|cli| Err(replace_process(cli, &["daemon".into(), "install".into()])),
    };
    match (verb, arguments.first().map(String::as_str)) {
        (Some("start"), _) => lifecycle.start(),
        (Some("daemon"), Some("install")) => lifecycle.install(),
        (Some("daemon"), Some("restart")) => lifecycle.restart(),
        (Some("daemon"), Some("uninstall")) => lifecycle.uninstall(),
        (Some("daemon"), _) => Err(Failure::usage(
            "daemon requires install, uninstall, or restart",
        )),
        _ => lifecycle.setup(),
    }
}

/// What `axon start` does, decided from the registration on disk.
#[derive(Debug, PartialEq, Eq)]
enum Plan {
    /// Nothing usable is registered for this copy: register both jobs.
    Install,
    /// This copy is registered completely: load what is not loaded and start the menu.
    Resume,
    /// Another copy is registered: change nothing, start its menu, and say how to switch.
    Elsewhere(String),
    /// This CLI is in no bundle and nothing is registered.
    NothingRegistered,
}

struct Lifecycle<'a> {
    socket: &'a Socket,
    jobs: &'a Jobs,
    cli: PathBuf,
    home: PathBuf,
    brew: Option<Brew>,
    /// Becomes the `daemon install` of the CLI it is given, so it returns only if it could not.
    hand_over: &'a dyn Fn(&Path) -> Result<(), Failure>,
}

/// Axon's own bundle around the CLI, as paths a plist can hold.
struct Bundle {
    app: String,
    main: String,
}

impl Lifecycle<'_> {
    /// Only Axon's own bundle is adopted. A consumer may ship this CLI inside their application, and
    /// registering that would relaunch their program at every login with nothing serving.
    fn bundle(&self) -> Option<Bundle> {
        let app = enclosing_app(&self.cli)?;
        let main = axon_main_executable(&app)?;
        Some(Bundle {
            app: app.to_str()?.into(),
            main: main.to_str()?.into(),
        })
    }

    // MARK: Verbs

    /// Brings this install up, registering it first when it has to. Opening Axon.app runs this, so it
    /// must never open the bundle itself.
    fn start(&self) -> Result<(), Failure> {
        let bundle = self.bundle();
        match (self.plan(bundle.as_ref()), bundle) {
            (Plan::Install, Some(bundle)) => {
                // Opening a quarantined copy runs it from a mount that disappears, which would leave
                // a login item pointing at nothing.
                if ephemeral_path_warning(&bundle.main).is_some() {
                    return Err(Failure::failed(format!(
                        "Axon is running from a temporary location ({}). Move Axon.app to \
                         Applications, then open it again.",
                        bundle.main
                    )));
                }
                self.install()
            }
            (Plan::Resume, bundle) => {
                for label in [DAEMON_LABEL, MENU_LABEL] {
                    if !self.jobs.state(label).loaded {
                        self.jobs.load(label)?;
                    }
                }
                self.start_menu_if_stopped()?;
                let app = bundle.map_or_else(|| "this install".into(), |bundle| bundle.app);
                print(&format!("Axon is running from {app}"));
                Ok(())
            }
            (Plan::Elsewhere(registered), bundle) => {
                if self.jobs.is_registered(MENU_LABEL) {
                    if !self.jobs.state(MENU_LABEL).loaded {
                        self.jobs.load(MENU_LABEL)?;
                    }
                    self.start_menu_if_stopped()?;
                }
                print(&format!(
                    "Axon is registered from {registered}, which keeps running."
                ));
                if let Some(Bundle { app, .. }) = bundle {
                    print(&format!(
                        "This copy ({app}) is not the registered one. To switch to it, choose Use \
                         This Copy in its menu, or run:\n  {app}/{CLI} daemon install"
                    ));
                }
                Ok(())
            }
            (Plan::Install | Plan::NothingRegistered, _) => Err(Failure::failed(
                "No Axon is registered. Open Axon.app, or run its Contents/Resources/bin/axon \
                 daemon install.",
            )),
        }
    }

    /// `start`, then the Accessibility prompt if the daemon does not hold the grant yet.
    fn setup(&self) -> Result<(), Failure> {
        self.start()?;
        let ready = self.wait_until_ready(Duration::from_secs(5), |_| Ok(()));
        if !ready.is_ok_and(|answer| answer.accessible) {
            self.socket
                .call("permit", READY_TIMEOUT)
                .map_err(|error| Failure::failed(error.message))?;
        }
        let answer = health(self.socket, Duration::from_secs(10));
        let accessible = answer
            .as_ref()
            .is_ok_and(|result| Answer::read(result).is_some_and(|answer| answer.accessible));
        print(&format!(
            "Daemon: {}\nSocket: {}\nAccessibility: {}",
            if answer.is_ok() {
                "running"
            } else {
                "not running"
            },
            self.socket.endpoint(),
            if accessible { "granted" } else { "not granted" },
        ));
        if accessible {
            print(
                "\nRegister with an MCP client:\n  claude mcp add axon -- axon mcp\n  codex mcp add axon -- axon mcp",
            );
        }
        Ok(())
    }

    /// `daemon install`: registers this copy, whichever was registered before. A copy in one of Axon's
    /// version folders goes to the fixed place first, and is registered from there.
    fn install(&self) -> Result<(), Failure> {
        let Some(Bundle { app, main }) = self.bundle() else {
            return Err(Failure::failed(format!(
                "{} is not inside Axon.app, and the macOS daemon ships only inside Axon.app. Run \
                 scripts/package-app and install from its bundle, or for development run \
                 `cargo run -p axon-mac -- serve` with AXON_SOCKET_PATH set.",
                self.cli.display()
            )));
        };
        let endpoint = self.socket.endpoint();
        let daemon = Job::daemon(&main, &endpoint, |key| env::var(key).ok());
        let menu = Job::menu(&app, &endpoint);
        // Before anything is stopped: a bundle that cannot run must not cost the one that does.
        for (job, name) in [(&daemon, "daemon"), (&menu, "menu")] {
            if !is_executable_file(Path::new(&job.program)) {
                return Err(Failure::failed(format!(
                    "this Axon.app cannot be registered: the {name} executable {} is missing. \
                     Reinstall Axon.",
                    job.program
                )));
            }
        }
        if placement::is_versioned(Path::new(&app), &self.home) {
            match self
                .move_to_fixed_place(Path::new(&app))
                .and_then(|cli| (self.hand_over)(&cli))
            {
                Ok(()) => return Ok(()),
                Err(failure) => eprintln!(
                    "axon: Axon stays at {app}, because it could not be moved to {}: {}",
                    placement::fixed_app(&self.home).display(),
                    failure.message
                ),
            }
        }
        if let Some(warning) = ephemeral_path_warning(&main) {
            eprintln!("axon: warning: {warning}");
        }
        self.stop_unsupervised_daemon()?;
        let answer = self.register(&daemon, &menu, || {
            self.wait_until_ready(READY_TIMEOUT, |answer| {
                answer.is_from(&main, true)?;
                // A daemon launchd does not run can hold the socket and must not pass for this one.
                match self.jobs.state(DAEMON_LABEL).process_id {
                    Some(pid) if pid == answer.pid => Ok(()),
                    pid => Err(format!(
                        "the daemon answering (pid {}) is not {DAEMON_LABEL} (pid {})",
                        answer.pid,
                        pid.map_or_else(|| "none".into(), |pid| pid.to_string())
                    )),
                }
            })
        })?;
        print(&format!(
            "registered {DAEMON_LABEL} -> {main}\n\
             identity: {BUNDLE_IDENTIFIER} (app bundle; permissions persist across upgrades)\n\
             registered {MENU_LABEL} -> {}\n\
             daemon ready (pid {}, version {})",
            menu.program, answer.pid, answer.version
        ));
        // Only now that this install is known to answer.
        self.remove_retired_credential_index();
        // Before the folder its plist names is removed.
        self.retire_updater()?;
        self.remove_version_folders(Path::new(&app));
        Ok(())
    }

    /// Copies this bundle to the fixed place and returns the CLI in it. This one stays until the copy is
    /// known to answer.
    fn move_to_fixed_place(&self, app: &Path) -> Result<PathBuf, Failure> {
        let target = placement::fixed_app(&self.home);
        let version = version_of(app).unwrap_or_default();
        // Let go of when this process becomes the copy's.
        let _lock = placement::lock(&self.home)?;
        placement::place(app, &target, &version, self.brew.as_ref())?;
        print(&format!(
            "moved Axon {version} from {} to {}, where every later version goes too",
            app.display(),
            target.display()
        ));
        Ok(target.join(CLI))
    }

    /// Bounces each registered job and rewrites neither, whatever copy is asking, so restarting from a
    /// build directory cannot repoint a working registration at a path about to disappear.
    fn restart(&self) -> Result<(), Failure> {
        if !self.jobs.is_registered(DAEMON_LABEL) {
            return Err(Failure::failed(format!(
                "{DAEMON_LABEL} is not registered; run `axon daemon install` from the permanent \
                 install path first"
            )));
        }
        let registered = self.jobs.program(DAEMON_LABEL).unwrap_or_default();
        let answer = self.bounce(|| {
            self.wait_until_ready(READY_TIMEOUT, |answer| answer.is_from(&registered, false))
        })?;
        print(&format!("restarted {DAEMON_LABEL} -> {registered}"));
        if self.jobs.is_registered(MENU_LABEL) {
            let menu = self.jobs.program(MENU_LABEL).unwrap_or_default();
            print(&format!("restarted {MENU_LABEL} -> {menu}"));
        }
        print(&format!(
            "daemon ready (pid {}, version {})",
            answer.pid, answer.version
        ));
        Ok(())
    }

    fn uninstall(&self) -> Result<(), Failure> {
        for label in [MENU_LABEL, DAEMON_LABEL] {
            // The registration goes even when launchd will not let go of the job, so that it cannot
            // come back at the next login.
            let _ = self.jobs.unload(label);
            self.jobs.remove(label)?;
        }
        print(&format!("unregistered {MENU_LABEL} and {DAEMON_LABEL}"));
        Ok(())
    }

    // MARK: Decisions and transactions

    fn plan(&self, bundle: Option<&Bundle>) -> Plan {
        let registered = self
            .jobs
            .plist(DAEMON_LABEL)
            .and_then(|plist| Some((self.jobs.program(DAEMON_LABEL)?, plist)));
        let Some((program, plist)) = registered else {
            return bundle.map_or(Plan::NothingRegistered, |_| Plan::Install);
        };
        let Some(bundle) = bundle.filter(|bundle| same_path(&program, &bundle.main)) else {
            return Plan::Elsewhere(program);
        };
        let expected_menu = Job::menu(&bundle.app, "").program;
        let menu_is_ours = self
            .jobs
            .program(MENU_LABEL)
            .is_some_and(|menu| same_path(&menu, &expected_menu));
        if menu_is_ours && !is_stale(&plist) {
            Plan::Resume
        } else {
            Plan::Install
        }
    }

    /// A running menu is left alone, so opening Axon.app while it is up does nothing.
    fn start_menu_if_stopped(&self) -> Result<(), Failure> {
        match self.jobs.state(MENU_LABEL).process_id {
            Some(_) => Ok(()),
            None => self.jobs.kickstart(MENU_LABEL),
        }
    }

    /// Registers both jobs as one transaction and returns the new daemon's first answer.
    ///
    /// Both plists are written before either job is touched, and the menu comes back only once the
    /// daemon answers, so it never starts against the daemon being replaced. Any failure puts back the
    /// plists that were there and loads whatever was loaded, so the old registration keeps working.
    fn register(
        &self,
        daemon: &Job,
        menu: &Job,
        ready: impl FnOnce() -> Result<Answer, Failure>,
    ) -> Result<Answer, Failure> {
        let before = [
            Snapshot::take(self.jobs, daemon.label)?,
            Snapshot::take(self.jobs, menu.label)?,
        ];
        let mut step = "write the daemon registration";
        let attempt = || {
            self.jobs.register(daemon)?;
            step = "write the menu registration";
            self.jobs.register(menu)?;
            step = "stop the menu";
            self.jobs.unload(menu.label)?;
            step = "stop the daemon";
            self.jobs.unload(daemon.label)?;
            step = "start the daemon";
            self.jobs.load(daemon.label)?;
            step = "wait for the daemon to become ready";
            let answer = ready()?;
            step = "start the menu";
            self.jobs.load(menu.label)?;
            Ok(answer)
        };
        attempt().map_err(|failure: Failure| {
            let failures = self.restore(&before);
            let restored = if failures.is_empty() {
                "The previous registration was restored.".into()
            } else {
                format!(
                    "Restoring the previous registration also failed: {}",
                    failures.join("; ")
                )
            };
            Failure::failed(format!(
                "daemon install failed to {step}: {}. {restored}",
                failure.message
            ))
        })
    }

    /// Puts everything back, daemon first, going on past failures and returning them.
    fn restore(&self, before: &[Snapshot; 2]) -> Vec<String> {
        let unload = [MENU_LABEL, DAEMON_LABEL].map(|label| self.jobs.unload(label));
        let plists = before.each_ref().map(|snapshot| match &snapshot.plist {
            Some(plist) => self.jobs.write(snapshot.label, plist),
            None => self.jobs.remove(snapshot.label),
        });
        let load = before.each_ref().map(|snapshot| {
            if snapshot.loaded {
                self.jobs.load(snapshot.label)
            } else {
                Ok(())
            }
        });
        unload
            .into_iter()
            .chain(plists)
            .chain(load)
            .filter_map(|result| Some(result.err()?.message))
            .collect()
    }

    /// A registration from before there was a menu job has only the daemon's plist, and restarting
    /// adds none: that would make whichever CLI asked the registered one.
    fn bounce(&self, ready: impl FnOnce() -> Result<Answer, Failure>) -> Result<Answer, Failure> {
        let with_menu = self.jobs.is_registered(MENU_LABEL);
        if with_menu {
            self.jobs.unload(MENU_LABEL)?;
        }
        let outcome = self
            .jobs
            .unload(DAEMON_LABEL)
            .and_then(|()| self.jobs.load(DAEMON_LABEL))
            .and_then(|()| ready());
        if with_menu {
            // The menu is what shows a person that something is wrong, so it comes back either way.
            let menu = self.jobs.load(MENU_LABEL);
            if outcome.is_ok() {
                menu?;
            }
        }
        outcome
    }

    /// Stops a daemon that answers from outside launchd: an earlier Axon that was opened rather than
    /// registered. It holds the socket, so the one about to be registered could never serve.
    fn stop_unsupervised_daemon(&self) -> Result<(), Failure> {
        let answering = health(self.socket, Duration::from_secs(2))
            .ok()
            .and_then(|result| Answer::read(&result));
        let Some(Answer { pid, version, .. }) = answering else {
            return Ok(());
        };
        if self.jobs.state(DAEMON_LABEL).process_id == Some(pid) {
            return Ok(());
        }
        let _ = self.socket.call("shutdown", Duration::from_secs(2));
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.socket.call("health", Duration::from_secs(1)).is_ok() {
            if Instant::now() >= deadline {
                return Err(Failure::failed(format!(
                    "Axon {version} (pid {pid}) is running outside launchd and did not stop. Quit \
                     it from its menu bar item, then run this again."
                )));
            }
            thread::sleep(POLL);
        }
        print(&format!(
            "stopped Axon {version} (pid {pid}), which was running outside launchd"
        ));
        Ok(())
    }

    /// Waits for an answer `accept` takes. An answer is the contract, because a socket that exists
    /// proves only that some process bound it.
    fn wait_until_ready(
        &self,
        timeout: Duration,
        accept: impl Fn(&Answer) -> Result<(), String>,
    ) -> Result<Answer, Failure> {
        let deadline = Instant::now() + timeout;
        loop {
            let refused = match health(self.socket, Duration::from_secs(2)) {
                Ok(result) => match Answer::read(&result) {
                    Some(answer) => match accept(&answer) {
                        Ok(()) => return Ok(answer),
                        Err(refused) => refused,
                    },
                    None => "the daemon's health answer could not be read".into(),
                },
                Err(refused) => refused,
            };
            if Instant::now() >= deadline {
                return Err(Failure::failed(format!(
                    "daemon did not become ready at {}: {refused}",
                    self.socket.endpoint()
                )));
            }
            thread::sleep(POLL);
        }
    }

    // MARK: Cleaning up after a proven install. None of it can undo one, so failures are only said.

    /// Releases before 0.4.0 left digests of secret values here. The Keychain key that made them
    /// meaningful is left alone, because deleting another binary's item can raise a prompt.
    fn remove_retired_credential_index(&self) {
        let index = self
            .home
            .join("Library/Application Support/Axon/active-credential-index.json");
        let index_path = index.display();
        match fs::remove_file(&index) {
            Ok(()) => print(&format!(
                "removed the retired 1Password active-credential index at {index_path}"
            )),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return,
            Err(error) => print(&format!(
                "could not remove the retired active-credential index at {index_path}: {error}"
            )),
        };
    }

    /// Moves the `axon` on PATH out of the version folders and removes those nothing uses any more. Only
    /// for an install that is Axon's own to manage: a copy anywhere else says nothing about them.
    fn remove_version_folders(&self, app: &Path) {
        if !placement::is_fixed(app, &self.home) && !placement::is_versioned(app, &self.home) {
            return;
        }
        let versions = placement::versions(&self.home);
        if orphans(&versions, &[]).is_empty() {
            return;
        }
        let _lock = match placement::lock(&self.home) {
            Ok(lock) => lock,
            Err(failure) => {
                print(&format!(
                    "left the old installs in {}: {}",
                    versions.display(),
                    failure.message
                ));
                return;
            }
        };
        let cli = app.join(CLI);
        placement::repoint_link(&self.home, &cli);
        let in_use: Vec<PathBuf> = [DAEMON_LABEL, MENU_LABEL]
            .iter()
            .filter_map(|label| self.jobs.program(label).map(PathBuf::from))
            .chain([
                app.to_path_buf(),
                self.cli.clone(),
                placement::link(&self.home),
            ])
            .collect();
        let mut removed = false;
        for directory in orphans(&versions, &in_use) {
            let path = directory.display();
            match fs::remove_dir_all(&directory) {
                Ok(()) => {
                    removed = true;
                    print(&format!("removed the old install {path}"));
                }
                Err(error) => {
                    print(&format!("could not remove {path}: {error}"));
                }
            }
        }
        if removed {
            print(&format!(
                "An MCP client or script that names a path in a removed folder has to name this one                  instead: {}",
                cli.display()
            ));
        }
    }

    /// Removes the update job's plist when this process is that job, so that it does not run again at
    /// the next login. The job itself stays loaded and exited, because one that unloads itself is
    /// killed by it; the next menu to start clears it.
    fn retire_updater(&self) -> Result<(), Failure> {
        if self.jobs.state(UPDATER_LABEL).process_id == Some(std::process::id()) {
            self.jobs.remove(UPDATER_LABEL)?;
        }
        Ok(())
    }
}

/// A job's plist and whether it was loaded, before an install touched it.
struct Snapshot {
    label: &'static str,
    plist: Option<Vec<u8>>,
    loaded: bool,
}

impl Snapshot {
    fn take(jobs: &Jobs, label: &'static str) -> Result<Self, Failure> {
        let path = jobs.plist_path(label);
        let plist = match fs::read(&path) {
            Ok(plist) => Some(plist),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            // Going on would delete, on a rollback, a plist that could not be saved.
            Err(error) => {
                return Err(Failure::failed(format!(
                    "could not read {}: {error}",
                    path.display()
                )));
            }
        };
        Ok(Self {
            label,
            plist,
            loaded: jobs.state(label).loaded,
        })
    }
}

/// The parts of a daemon's `health` that identify it. Read one by one, because the daemon being
/// replaced or restarted may be any earlier release.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Answer {
    pid: u32,
    version: String,
    /// Where it runs from, unless it is a release too old to say.
    executable: Option<String>,
    accessible: bool,
}

impl Answer {
    fn read(result: &Value) -> Option<Self> {
        let permissions = result["permissions"].as_array();
        Some(Self {
            pid: result["processId"].as_u64()?.try_into().ok()?,
            version: result["version"].as_str()?.into(),
            executable: result["provenance"]["executablePath"]
                .as_str()
                .map(Into::into),
            accessible: permissions.is_some_and(|permissions| {
                permissions.iter().any(|permission| {
                    permission["name"] == ACCESSIBILITY && permission["granted"] == true
                })
            }),
        })
    }

    /// Whether this is the daemon at `program`. Without `strict`, a daemon that does not say where it
    /// runs is taken at its word.
    fn is_from(&self, program: &str, strict: bool) -> Result<(), String> {
        match &self.executable {
            Some(executable) if same_path(executable, program) => Ok(()),
            None if !strict => Ok(()),
            executable => Err(format!(
                "the daemon answering is {} (pid {}), not {program}",
                executable.as_deref().unwrap_or("unknown"),
                self.pid
            )),
        }
    }
}

fn health(socket: &Socket, timeout: Duration) -> Result<Value, String> {
    let answer = socket
        .call("health", timeout)
        .map_err(|error| error.message)?;
    let mut answer: Value = serde_json::from_str(&answer).map_err(|error| error.to_string())?;
    match answer.get("error") {
        Some(error) => Err(error["message"].as_str().unwrap_or("unknown error").into()),
        None => Ok(answer["result"].take()),
    }
}

/// A daemon plist this release would not write: with an argument, as the retired `serve` registration
/// had, or without the key that makes the main executable serve.
fn is_stale(plist: &plist::Dictionary) -> bool {
    let arguments = plist
        .get("ProgramArguments")
        .and_then(|value| value.as_array());
    let managed = plist
        .get("EnvironmentVariables")
        .and_then(|value| value.as_dictionary()?.get(MANAGED_KEY)?.as_string());
    arguments.is_none_or(|arguments| arguments.len() != 1) || managed != Some("1")
}

fn same_path(left: &str, right: &str) -> bool {
    let real = |path: &str| fs::canonicalize(path).unwrap_or_else(|_| path.into());
    real(left) == real(right)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::macos::{
        launchd::MENU_EXECUTABLE,
        placement::{MARKER, fixed_app, link, lock, versions},
        update::tests::{make_bundle, names},
    };
    use serde_json::json;
    use std::{
        cell::RefCell,
        collections::BTreeMap,
        io::{BufRead, BufReader, Write},
        os::unix::{
            fs::{PermissionsExt, symlink},
            net::UnixListener,
        },
        rc::Rc,
    };

    /// A launchd that remembers what is loaded, so both the order of a transaction and the state it
    /// leaves can be checked. Loading the daemon starts something that answers on its socket.
    #[derive(Default)]
    struct Launchd {
        loaded: BTreeMap<String, u32>,
        calls: Vec<String>,
        /// Labels that will not load.
        refuses: Vec<&'static str>,
        loads: u32,
    }

    struct Fixture {
        root: tempfile::TempDir,
        launchd: Rc<RefCell<Launchd>>,
        jobs: Jobs,
        socket: Socket,
    }

    impl Fixture {
        fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            let agents = root.path().join("LaunchAgents");
            let socket = root.path().join("d.sock");
            fs::create_dir(&agents).unwrap();
            let launchd = Rc::new(RefCell::new(Launchd::default()));
            let jobs = Jobs {
                agents,
                logs: root.path().join("Logs"),
                domain: "gui/501".into(),
                launchctl: Box::new({
                    let (launchd, socket) = (Rc::clone(&launchd), socket.clone());
                    move |arguments| Ok(launchctl(&mut launchd.borrow_mut(), &socket, arguments))
                }),
            };
            let fixture = Self {
                root,
                launchd,
                jobs,
                socket: Socket { path: socket },
            };
            fixture.make_install("0.4.1");
            fixture
        }

        /// An install with everything `daemon install` needs, in a place of its own.
        fn make_install(&self, version: &str) {
            let app = self.app(version);
            for program in [CLI, "Contents/MacOS/Axon", MENU_EXECUTABLE] {
                let path = app.join(program);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(&path, "").unwrap();
                fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            }
            let info = plist::Value::Dictionary(plist::Dictionary::from_iter([
                ("CFBundleIdentifier", BUNDLE_IDENTIFIER),
                ("CFBundleExecutable", "Axon"),
            ]));
            info.to_file_xml(app.join("Contents/Info.plist")).unwrap();
        }

        /// The home as the updater up to 0.5.0 leaves it for `new`: a finished folder for each version, and
        /// the link already moved to the new one.
        fn make_versions(&self, old: &[&str], new: &str) {
            for version in old.iter().chain([&new]) {
                let folder = versions(self.root.path()).join(version);
                make_bundle(&folder.join("Axon.app"), version);
                fs::write(folder.join(MARKER), version).unwrap();
            }
            let link = link(self.root.path());
            fs::create_dir_all(link.parent().unwrap()).unwrap();
            symlink(self.versioned(new).join(CLI), link).unwrap();
        }

        fn versioned(&self, version: &str) -> PathBuf {
            versions(self.root.path()).join(version).join("Axon.app")
        }

        /// `daemon install` run by the CLI in `app`. Handing over runs the one in the copy.
        fn install_from(&self, app: &Path) -> Result<(), Failure> {
            let hand_over = |cli: &Path| {
                assert!(
                    lock(self.root.path()).is_ok(),
                    "the lock is let go of first"
                );
                self.install_from(&cli.ancestors().nth(4).unwrap().canonicalize().unwrap())
            };
            Lifecycle {
                cli: app.join(CLI),
                hand_over: &hand_over,
                ..self.lifecycle("0.4.1")
            }
            .install()
        }

        #[track_caller]
        fn is_registered_from(&self, app: &Path) {
            let app = path(&app.canonicalize().unwrap());
            for (label, program) in [
                (DAEMON_LABEL, "Contents/MacOS/Axon"),
                (MENU_LABEL, MENU_EXECUTABLE),
            ] {
                let registered = self.jobs.program(label).unwrap();
                assert!(
                    same_path(&registered, &format!("{app}/{program}")),
                    "{registered}"
                );
            }
        }

        fn app(&self, version: &str) -> PathBuf {
            self.root.path().join(version).join("Axon.app")
        }

        fn main(&self, version: &str) -> String {
            path(&self.app(version).join("Contents/MacOS/Axon"))
        }

        fn lifecycle(&self, version: &str) -> Lifecycle<'_> {
            Lifecycle {
                socket: &self.socket,
                jobs: &self.jobs,
                cli: self.app(version).join(CLI),
                home: self.root.path().into(),
                brew: None,
                hand_over: &|cli| panic!("handed over to {}", cli.display()),
            }
        }

        fn unbundled(&self) -> Lifecycle<'_> {
            Lifecycle {
                cli: self.root.path().join("axon"),
                ..self.lifecycle("0.4.1")
            }
        }

        fn plan(&self, version: &str) -> Plan {
            let lifecycle = self.lifecycle(version);
            lifecycle.plan(lifecycle.bundle().as_ref())
        }

        fn register(&self, version: &str, ready: Result<(), &str>) -> Result<Answer, Failure> {
            let lifecycle = self.lifecycle(version);
            let bundle = lifecycle.bundle().unwrap();
            lifecycle.register(
                &Job::daemon(&bundle.main, "/tmp/x", |_| None),
                &Job::menu(&bundle.app, "/tmp/x"),
                || ready.map(|()| answer(None)).map_err(Failure::failed),
            )
        }

        /// A registration as 0.3.x wrote it: the daemon alone, from another place.
        fn write_old_registration(&self, program: &str) -> Vec<u8> {
            let plist = format!(
                "<plist version=\"1.0\"><dict><key>Label</key><string>{DAEMON_LABEL}</string>\
                 <key>ProgramArguments</key><array><string>{program}</string></array>\
                 <key>EnvironmentVariables</key><dict><key>{MANAGED_KEY}</key>\
                 <string>1</string></dict></dict></plist>"
            );
            self.jobs.write(DAEMON_LABEL, plist.as_bytes()).unwrap();
            plist.into_bytes()
        }

        fn load(&self, label: &str, pid: u32) {
            self.launchd.borrow_mut().loaded.insert(label.into(), pid);
        }

        fn loaded(&self) -> Vec<String> {
            self.launchd.borrow().loaded.keys().cloned().collect()
        }

        fn take_calls(&self) -> Vec<String> {
            std::mem::take(&mut self.launchd.borrow_mut().calls)
        }
    }

    fn path(path: &Path) -> String {
        path.to_str().unwrap().into()
    }

    fn launchctl(launchd: &mut Launchd, socket: &Path, arguments: &[&str]) -> (i32, String) {
        let last = Path::new(arguments.last().unwrap());
        let label = last.file_name().unwrap().to_str().unwrap();
        let label = label.strip_suffix(".plist").unwrap_or(label);
        if arguments[0] != "print" {
            launchd.calls.push(format!("{} {label}", arguments[0]));
        }
        let missing = (113, format!("Could not find service \"{label}\" in domain"));
        match arguments[0] {
            "bootstrap" => {
                if launchd.refuses.contains(&label) || launchd.loaded.contains_key(label) {
                    return (5, "Bootstrap failed: 5: Input/output error".into());
                }
                launchd.loads += 1;
                let pid = 500 + launchd.loads;
                launchd.loaded.insert(label.into(), pid);
                if label == DAEMON_LABEL {
                    let plist = plist::Value::from_file(last).unwrap();
                    let program = &plist.as_dictionary().unwrap()["ProgramArguments"];
                    let program = program.as_array().unwrap()[0].as_string().unwrap();
                    serve(socket, pid, program);
                }
                (0, String::new())
            }
            "bootout" => {
                if label == DAEMON_LABEL {
                    let _ = fs::remove_file(socket);
                }
                match launchd.loaded.remove(label) {
                    Some(_) => (0, String::new()),
                    None => (3, "Boot-out failed: 3: No such process".into()),
                }
            }
            _ => match launchd.loaded.get(label) {
                Some(pid) => (
                    0,
                    format!("{label} = {{\n\tstate = running\n\tpid = {pid}\n}}\n"),
                ),
                None => missing,
            },
        }
    }

    /// Answers every request as the daemon at `program`, until `shutdown` or its socket is removed.
    fn serve(socket: &Path, pid: u32, program: &str) {
        let _ = fs::remove_file(socket);
        let listener = UnixListener::bind(socket).unwrap();
        let result = json!({
            "processId": pid, "version": "9.9.9",
            "provenance": {"executablePath": program},
            "permissions": [{"name": ACCESSIBILITY, "granted": true}],
        });
        let socket = socket.to_path_buf();
        thread::spawn(move || {
            while let Ok((mut stream, _)) = listener.accept() {
                let mut line = String::new();
                let _ = BufReader::new(stream.try_clone().unwrap()).read_line(&mut line);
                let last = line.contains("\"shutdown\"");
                if last {
                    fs::remove_file(&socket).unwrap();
                }
                let _ = writeln!(stream, "{}", json!({"id": 1, "result": result}));
                if last {
                    return;
                }
            }
        });
    }

    fn answer(executable: Option<&str>) -> Answer {
        Answer {
            pid: 501,
            version: "9.9.9".into(),
            executable: executable.map(Into::into),
            accessible: true,
        }
    }

    const INSTALLED: [&str; 4] = [
        "bootout dev.axon.menu",
        "bootout dev.axon.daemon",
        "bootstrap dev.axon.daemon",
        "bootstrap dev.axon.menu",
    ];
    const BOTH: [&str; 2] = [DAEMON_LABEL, MENU_LABEL];

    // MARK: Installing

    #[test]
    fn an_update_repoints_both_jobs_and_retires_the_job_that_ran_it() {
        let fixture = Fixture::new();
        fixture.lifecycle("0.4.1").install().unwrap();
        let old = BOTH.map(|label| fs::read_to_string(fixture.jobs.plist_path(label)).unwrap());
        fixture.make_install("0.4.2");
        let index = fixture
            .root
            .path()
            .join("Library/Application Support/Axon/active-credential-index.json");
        fs::create_dir_all(index.parent().unwrap()).unwrap();
        fs::write(&index, "{}").unwrap();
        fixture.jobs.write(UPDATER_LABEL, b"placeholder").unwrap();
        fixture.load(UPDATER_LABEL, std::process::id());
        fixture.take_calls();

        fixture.lifecycle("0.4.2").install().unwrap();

        assert_eq!(fixture.take_calls(), INSTALLED);
        for (label, old) in BOTH.iter().zip(old) {
            let new = fs::read_to_string(fixture.jobs.plist_path(label)).unwrap();
            assert_eq!(
                new,
                old.replace("/0.4.1/", "/0.4.2/"),
                "only the path moves"
            );
        }
        assert_eq!(
            fixture.loaded(),
            [DAEMON_LABEL, MENU_LABEL, UPDATER_LABEL],
            "a job cannot unload itself"
        );
        assert!(!fixture.jobs.is_registered(UPDATER_LABEL));
        assert!(!index.exists());
    }

    #[test]
    fn an_install_by_hand_leaves_a_running_updater_alone() {
        let fixture = Fixture::new();
        fixture.jobs.write(UPDATER_LABEL, b"placeholder").unwrap();
        fixture.load(UPDATER_LABEL, 1);
        fixture.lifecycle("0.4.1").install().unwrap();
        assert!(fixture.jobs.is_registered(UPDATER_LABEL));
    }

    #[test]
    fn install_adds_the_menu_to_a_registration_that_had_none() {
        let fixture = Fixture::new();
        fixture.write_old_registration("/old/Axon.app/Contents/MacOS/Axon");
        fixture.load(DAEMON_LABEL, 42);
        fixture.lifecycle("0.4.1").install().unwrap();
        assert_eq!(
            fixture.jobs.program(DAEMON_LABEL).unwrap(),
            fixture.main("0.4.1")
        );
        assert_eq!(fixture.loaded(), BOTH);
        assert_ne!(fixture.launchd.borrow().loaded[DAEMON_LABEL], 42);
    }

    #[test]
    fn the_menu_starts_only_after_the_daemon_is_ready() {
        let fixture = Fixture::new();
        let lifecycle = fixture.lifecycle("0.4.1");
        let bundle = lifecycle.bundle().unwrap();
        let ready = || {
            assert_eq!(fixture.loaded(), [DAEMON_LABEL]);
            Ok(answer(None))
        };
        let daemon = Job::daemon(&bundle.main, "/tmp/x", |_| None);
        lifecycle
            .register(&daemon, &Job::menu(&bundle.app, "/tmp/x"), ready)
            .unwrap();
        assert_eq!(fixture.loaded(), BOTH);
    }

    #[test]
    fn a_failed_install_restores_the_registration_that_was_there() {
        for (step, refuses, ready) in [
            ("start the daemon", Some(DAEMON_LABEL), Ok(())),
            (
                "wait for the daemon to become ready",
                None,
                Err("timed out"),
            ),
            ("start the menu", Some(MENU_LABEL), Ok(())),
        ] {
            let fixture = Fixture::new();
            let before = fixture.write_old_registration("/old/Axon.app/Contents/MacOS/Axon");
            fixture.load(DAEMON_LABEL, 42);
            fixture.launchd.borrow_mut().refuses.extend(refuses);

            let failure = fixture.register("0.4.1", ready).unwrap_err().message;

            assert!(
                failure.contains(&format!("failed to {step}: ")),
                "{failure}"
            );
            assert_eq!(
                fs::read(fixture.jobs.plist_path(DAEMON_LABEL)).unwrap(),
                before
            );
            assert!(!fixture.jobs.is_registered(MENU_LABEL));
            if refuses == Some(DAEMON_LABEL) {
                // launchd refuses the old daemon as well here, and that has to be said.
                assert!(
                    failure.contains("also failed: launchctl bootstrap"),
                    "{failure}"
                );
            } else {
                assert!(
                    failure.ends_with("The previous registration was restored."),
                    "{failure}"
                );
                assert_eq!(fixture.loaded(), [DAEMON_LABEL]);
            }
        }
    }

    #[test]
    fn a_job_launchd_still_holds_is_unloaded_and_loaded_again() {
        let fixture = Fixture::new();
        fixture.write_old_registration(&fixture.main("0.4.1"));
        fixture.load(DAEMON_LABEL, 42);
        fixture.jobs.load(DAEMON_LABEL).unwrap();
        assert_eq!(
            fixture.take_calls(),
            [INSTALLED[2], INSTALLED[1], INSTALLED[2]]
        );
        assert_ne!(fixture.launchd.borrow().loaded[DAEMON_LABEL], 42);
    }

    #[test]
    fn a_failed_first_install_leaves_nothing() {
        let fixture = Fixture::new();
        fixture.register("0.4.1", Err("timed out")).unwrap_err();
        assert!(!fixture.take_calls().contains(&INSTALLED[3].into()));
        assert!(BOTH.iter().all(|label| !fixture.jobs.is_registered(label)));
        assert!(fixture.loaded().is_empty());
    }

    #[test]
    fn a_plist_that_cannot_be_saved_stops_the_install_before_it_starts() {
        let fixture = Fixture::new();
        fs::create_dir(fixture.jobs.plist_path(MENU_LABEL)).unwrap();
        fixture.register("0.4.1", Ok(())).unwrap_err();
        assert!(fixture.take_calls().is_empty());
        assert!(!fixture.jobs.is_registered(DAEMON_LABEL));
    }

    #[test]
    fn install_refuses_an_incomplete_or_foreign_bundle_and_changes_nothing() {
        let fixture = Fixture::new();
        let app = fixture.app("0.4.1");
        let refusal = |lifecycle: Lifecycle| lifecycle.install().unwrap_err().message;
        assert!(refusal(fixture.unbundled()).contains("is not inside Axon.app"));
        fs::remove_file(app.join(MENU_EXECUTABLE)).unwrap();
        assert!(refusal(fixture.lifecycle("0.4.1")).contains("the menu executable"));
        let info = app.join("Contents/Info.plist");
        let foreign = fs::read_to_string(&info)
            .unwrap()
            .replace(BUNDLE_IDENTIFIER, "com.example");
        fs::write(&info, foreign).unwrap();
        assert!(refusal(fixture.lifecycle("0.4.1")).contains("is not inside Axon.app"));
        assert!(fixture.take_calls().is_empty());
        assert!(!fixture.jobs.is_registered(DAEMON_LABEL));
    }

    #[test]
    fn install_first_stops_a_daemon_launchd_does_not_run() {
        let fixture = Fixture::new();
        serve(&fixture.socket.path, 9, "/old/Axon");
        fixture.lifecycle("0.4.1").install().unwrap();
        let running = health(&fixture.socket, READY_TIMEOUT).unwrap();
        assert_eq!(
            running["provenance"]["executablePath"],
            fixture.main("0.4.1")
        );
    }

    // MARK: Out of the version folders

    #[test]
    fn a_versioned_install_moves_to_the_fixed_place_and_every_old_folder_goes() {
        let fixture = Fixture::new();
        let home = fixture.root.path();
        fixture.make_versions(&["0.4.1", "0.5.0"], "0.5.1");
        // Not Axon's, or not finished.
        for kept in ["0.3.9", "notes"] {
            fs::create_dir(versions(home).join(kept)).unwrap();
        }
        fixture.write_old_registration(&path(
            &fixture.versioned("0.5.0").join("Contents/MacOS/Axon"),
        ));
        fixture.jobs.write(UPDATER_LABEL, b"placeholder").unwrap();
        fixture.load(UPDATER_LABEL, std::process::id());

        fixture.install_from(&fixture.versioned("0.5.1")).unwrap();

        let app = fixed_app(home);
        fixture.is_registered_from(&app);
        assert_eq!(version_of(&app).as_deref(), Some("0.5.1"));
        assert_eq!(names(&versions(home)), ["0.3.9", "notes"]);
        assert_eq!(
            link(home).canonicalize().unwrap(),
            app.join(CLI).canonicalize().unwrap()
        );
        assert!(!fixture.jobs.is_registered(UPDATER_LABEL));

        // From the fixed place it is replaced and registered where it is.
        let before = fs::read(fixture.jobs.plist_path(DAEMON_LABEL)).unwrap();
        make_bundle(&app, "0.5.2");
        fixture.install_from(&app.canonicalize().unwrap()).unwrap();
        assert_eq!(
            fs::read(fixture.jobs.plist_path(DAEMON_LABEL)).unwrap(),
            before
        );
    }

    #[test]
    fn a_refused_move_registers_from_the_folder_and_keeps_only_that_one() {
        let fixture = Fixture::new();
        let home = fixture.root.path();
        fixture.make_versions(&["0.4.1", "0.5.0"], "0.5.1");
        make_bundle(&fixed_app(home), "0.6.0");
        fixture.install_from(&fixture.versioned("0.5.1")).unwrap();
        fixture.is_registered_from(&fixture.versioned("0.5.1"));
        assert_eq!(names(&versions(home)), ["0.5.1"]);
        assert_eq!(version_of(&fixed_app(home)).as_deref(), Some("0.6.0"));
        assert!(link(home).canonicalize().is_ok());
    }

    #[test]
    fn an_update_in_progress_stops_the_move_and_the_cleanup_but_not_the_install() {
        let fixture = Fixture::new();
        let home = fixture.root.path();
        fixture.make_versions(&["0.5.0"], "0.5.1");
        let held = lock(home).unwrap();
        fixture.install_from(&fixture.versioned("0.5.1")).unwrap();
        fixture.is_registered_from(&fixture.versioned("0.5.1"));
        assert!(!home.join("Applications").exists());
        assert_eq!(names(&versions(home)), ["0.5.0", "0.5.1"]);
        drop(held);
        fixture.install_from(&fixture.versioned("0.5.1")).unwrap();
        fixture.is_registered_from(&fixed_app(home));
        assert!(names(&versions(home)).is_empty());
    }

    #[test]
    fn folders_stay_until_the_new_daemon_answers_and_while_anything_uses_them() {
        let fixture = Fixture::new();
        let home = fixture.root.path();
        fixture.make_versions(&["0.4.1", "0.5.0"], "0.5.1");
        fixture.launchd.borrow_mut().refuses.push(DAEMON_LABEL);
        let app = fixed_app(home);
        make_bundle(&app, "0.5.1");
        let app = app.canonicalize().unwrap();
        fixture.install_from(&app).unwrap_err();
        assert_eq!(names(&versions(home)), ["0.4.1", "0.5.0", "0.5.1"]);
        assert!(link(home).canonicalize().unwrap().ends_with(CLI));
        assert_ne!(link(home).canonicalize().unwrap(), app.join(CLI));
        fixture.launchd.borrow_mut().refuses.clear();

        // The menu's registration, the running command, and a link that is not Axon's to move but leads
        // there by way of another.
        fixture
            .jobs
            .register(&Job::menu(&path(&fixture.versioned("0.4.1")), "/tmp/x"))
            .unwrap();
        let other = home.join("other");
        fs::rename(link(home), &other).unwrap();
        symlink(&other, link(home)).unwrap();
        Lifecycle {
            cli: fixture.versioned("0.5.0").join(CLI),
            ..fixture.lifecycle("0.4.1")
        }
        .remove_version_folders(&app);
        assert_eq!(names(&versions(home)), ["0.4.1", "0.5.0"]);
        assert_eq!(fs::read_link(link(home)).unwrap(), app.join(CLI));
    }

    #[test]
    fn a_copy_anywhere_else_leaves_the_version_folders_alone() {
        let fixture = Fixture::new();
        fixture.make_versions(&["0.4.1"], "0.5.0");
        fixture.lifecycle("0.4.1").install().unwrap();
        assert_eq!(names(&versions(fixture.root.path())), ["0.4.1", "0.5.0"]);
        assert!(!fixture.root.path().join("Applications").exists());
    }

    // MARK: Restarting and removing

    #[test]
    fn restart_bounces_what_is_registered_and_rewrites_nothing() {
        let fixture = Fixture::new();
        fixture.make_install("0.4.2");
        fixture.lifecycle("0.4.1").install().unwrap();
        fixture.take_calls();
        // From another copy, which must not become the registered one.
        fixture.lifecycle("0.4.2").restart().unwrap();
        assert_eq!(fixture.take_calls(), INSTALLED);
        assert_eq!(
            fixture.jobs.program(DAEMON_LABEL).unwrap(),
            fixture.main("0.4.1")
        );
    }

    #[test]
    fn restart_adds_no_menu_to_a_registration_without_one() {
        let fixture = Fixture::new();
        fixture.write_old_registration(&fixture.main("0.4.1"));
        fixture.load(DAEMON_LABEL, 42);
        fixture.unbundled().restart().unwrap();
        assert_eq!(fixture.take_calls(), [INSTALLED[1], INSTALLED[2]]);
        assert!(!fixture.jobs.is_registered(MENU_LABEL));
    }

    #[test]
    fn restart_with_nothing_registered_names_the_command_that_registers() {
        let fixture = Fixture::new();
        let failure = fixture.lifecycle("0.4.1").restart().unwrap_err();
        assert!(failure.message.contains("axon daemon install"));
        assert!(fixture.take_calls().is_empty());
    }

    #[test]
    fn a_restart_whose_daemon_never_answers_still_brings_the_menu_back() {
        let fixture = Fixture::new();
        fixture.lifecycle("0.4.1").install().unwrap();
        let lifecycle = fixture.lifecycle("0.4.1");
        let failure = lifecycle
            .bounce(|| Err(Failure::failed("timed out")))
            .unwrap_err();
        assert_eq!(failure.message, "timed out");
        assert_eq!(fixture.loaded(), BOTH);
    }

    #[test]
    fn uninstall_removes_both_jobs_and_can_be_repeated() {
        let fixture = Fixture::new();
        fixture.lifecycle("0.4.1").install().unwrap();
        for _ in 0..2 {
            fixture.unbundled().uninstall().unwrap();
            assert!(fixture.loaded().is_empty());
            assert!(BOTH.iter().all(|label| !fixture.jobs.is_registered(label)));
        }
    }

    // MARK: Starting

    #[test]
    fn start_installs_unless_this_copy_is_registered_completely() {
        let fixture = Fixture::new();
        assert_eq!(fixture.plan("0.4.1"), Plan::Install, "nothing registered");
        fixture.write_old_registration(&fixture.main("0.4.1"));
        assert_eq!(fixture.plan("0.4.1"), Plan::Install, "no menu");

        fixture.lifecycle("0.4.1").install().unwrap();
        assert_eq!(fixture.plan("0.4.1"), Plan::Resume);

        let daemon = fs::read_to_string(fixture.jobs.plist_path(DAEMON_LABEL)).unwrap();
        for stale in [
            daemon.replace(MANAGED_KEY, "OTHER"),
            daemon.replace("</array>", "<string>serve</string></array>"),
        ] {
            assert_ne!(stale, daemon);
            fixture.jobs.write(DAEMON_LABEL, stale.as_bytes()).unwrap();
            assert_eq!(fixture.plan("0.4.1"), Plan::Install, "{stale}");
        }
        fixture.jobs.write(DAEMON_LABEL, daemon.as_bytes()).unwrap();
        fixture
            .jobs
            .register(&Job::menu("/Applications/Other.app", "/tmp/x"))
            .unwrap();
        assert_eq!(fixture.plan("0.4.1"), Plan::Install, "another copy's menu");
    }

    /// Foundation spelled accented paths decomposed, so 0.4.1's plists do; this CLI keeps the
    /// spelling on disk. They name one file, and the registration must not read as another copy's.
    #[test]
    fn a_registration_spelled_as_foundation_spelled_it_is_still_this_copys() {
        let fixture = Fixture::new();
        let (typed, foundation) = ("café", "cafe\u{301}");
        assert_ne!(typed, foundation);
        fixture.make_install(typed);
        let lifecycle = fixture.lifecycle(typed);
        let bundle = lifecycle.bundle().unwrap();
        let app = bundle.app.replace(typed, foundation);
        let main = bundle.main.replace(typed, foundation);
        for job in [
            Job::daemon(&main, "/tmp/x", |_| None),
            Job::menu(&app, "/tmp/x"),
        ] {
            fixture.jobs.register(&job).unwrap();
        }
        assert_eq!(lifecycle.plan(Some(&bundle)), Plan::Resume);
    }

    #[test]
    fn start_loads_what_is_down_and_leaves_what_is_up() {
        let fixture = Fixture::new();
        fixture.lifecycle("0.4.1").install().unwrap();
        fixture.take_calls();
        fixture.lifecycle("0.4.1").start().unwrap();
        assert!(fixture.take_calls().is_empty(), "everything is running");

        fixture.jobs.unload_all().unwrap();
        fixture.take_calls();
        fixture.lifecycle("0.4.1").start().unwrap();
        assert_eq!(fixture.take_calls(), [INSTALLED[2], INSTALLED[3]]);
    }

    #[test]
    fn start_leaves_another_copys_registration_alone_and_starts_its_menu() {
        let fixture = Fixture::new();
        fixture.make_install("0.4.2");
        fixture.lifecycle("0.4.1").install().unwrap();
        let before = fs::read(fixture.jobs.plist_path(DAEMON_LABEL)).unwrap();
        fixture.jobs.unload(MENU_LABEL).unwrap();
        fixture.take_calls();
        let elsewhere = Plan::Elsewhere(fixture.main("0.4.1"));
        assert_eq!(fixture.plan("0.4.2"), elsewhere);
        assert_eq!(fixture.unbundled().plan(None), elsewhere);

        fixture.lifecycle("0.4.2").start().unwrap();
        assert_eq!(fixture.take_calls(), [INSTALLED[3]]);
        assert_eq!(
            fs::read(fixture.jobs.plist_path(DAEMON_LABEL)).unwrap(),
            before
        );
    }

    #[test]
    fn start_registers_nothing_from_a_temporary_place_or_from_no_bundle() {
        let fixture = Fixture::new();
        // The fixture's own bundle is in a temporary directory, as a translocated one is.
        let failure = fixture.lifecycle("0.4.1").start().unwrap_err();
        assert!(failure.message.contains("Move Axon.app to Applications"));
        let failure = fixture.unbundled().start().unwrap_err();
        assert!(failure.message.starts_with("No Axon is registered."));
        assert!(fixture.take_calls().is_empty());
    }

    // MARK: Who is answering

    #[test]
    fn a_new_daemon_must_say_where_it_runs_and_an_old_one_may_not_contradict() {
        let program = "/A.app/Contents/MacOS/Axon";
        assert!(answer(Some(program)).is_from(program, true).is_ok());
        assert!(answer(Some("/other/Axon")).is_from(program, false).is_err());
        assert!(answer(None).is_from(program, false).is_ok());
        assert!(answer(None).is_from(program, true).is_err());
    }

    #[test]
    fn waiting_gives_up_with_the_last_reason() {
        let fixture = Fixture::new();
        let lifecycle = fixture.lifecycle("0.4.1");
        let wait = |accept: fn(&Answer) -> Result<(), String>| {
            lifecycle
                .wait_until_ready(Duration::from_millis(120), accept)
                .unwrap_err()
                .message
        };
        assert!(wait(|_| Ok(())).contains("could not connect"));
        serve(&fixture.socket.path, 9, "/old/Axon");
        assert!(wait(|_| Err("not that one".into())).ends_with("not that one"));
    }
}
