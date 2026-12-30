//! `start`, `setup` and `daemon`: registering the Axon.app around this CLI and keeping it running.
//!
//! The daemon and its menu are installed, restarted and removed together. A daemon without its menu has
//! no visible presence, and a menu without its daemon shows only an error.
//!
//! An update ends here too. The menu of the release being replaced starts `dev.axon.updater`, which
//! runs this release's `axon daemon install`, so what `install` does decides whether an updating user
//! keeps a working daemon under the identity their permissions are recorded against.

use super::{
    ACCESSIBILITY, BUNDLE_IDENTIFIER, Socket, axon_main_executable, enclosing_app,
    finished_installs, home, install_root, is_executable_file, is_inside, is_version,
    launchd::{DAEMON_LABEL, Job, Jobs, MANAGED_KEY, MENU_LABEL, UPDATER_LABEL},
    resolved_executable,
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

const CLI: &str = "Contents/Resources/bin/axon";
const READY_TIMEOUT: Duration = Duration::from_secs(30);
const POLL: Duration = Duration::from_millis(50);
/// How many finished installs survive: this one, and the one before it to go back to by hand.
const KEPT_INSTALLS: usize = 2;

pub(super) fn run(verb: Option<&str>, arguments: &[String], socket: &Socket) -> Result<(), Failure> {
    let lifecycle = Lifecycle {
        socket,
        jobs: &Jobs::installed(),
        cli: resolved_executable()?,
        home: home(),
        installs: install_root(),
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
    installs: PathBuf,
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
            if answer.is_ok() { "running" } else { "not running" },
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

    /// `daemon install`: registers this copy, whichever was registered before.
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
        self.prune_superseded_installs(Path::new(&app));
        self.retire_updater()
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
        let mut attempt = || {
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

    /// Removes older installs beside this one. Only for the versioned layout `install.sh` writes: a
    /// bundle anywhere else is replaced in place and leaves nothing behind.
    fn prune_superseded_installs(&self, app: &Path) {
        let Some(version) = app.parent().filter(|directory| is_finished_install(directory)) else {
            return;
        };
        let Some(root) = version.parent() else {
            return;
        };
        let registered = self.jobs.program(DAEMON_LABEL);
        let mut protected = vec![app];
        protected.extend(registered.as_deref().map(Path::new));
        for directory in superseded(root, &protected) {
            let path = directory.display();
            match fs::remove_dir_all(&directory) {
                Ok(()) => print(&format!("pruned superseded install {path}")),
                Err(error) => print(&format!("could not prune {path}: {error}")),
            };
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
    let arguments = plist.get("ProgramArguments").and_then(|value| value.as_array());
    let managed = plist
        .get("EnvironmentVariables")
        .and_then(|value| value.as_dictionary()?.get(MANAGED_KEY)?.as_string());
    arguments.is_none_or(|arguments| arguments.len() != 1) || managed != Some("1")
}

fn same_path(left: &str, right: &str) -> bool {
    let real = |path: &str| fs::canonicalize(path).unwrap_or_else(|_| path.into());
    real(left) == real(right)
}

/// Installs under `root` that may be removed, oldest first: every finished one but the newest few, and
/// never one that holds a protected path.
fn superseded(root: &Path, protected: &[&Path]) -> Vec<PathBuf> {
    let mut installs = finished_installs(root);
    installs.drain(..KEPT_INSTALLS.min(installs.len()));
    installs.retain(|install| !protected.iter().any(|path| is_inside(path, install)));
    installs.reverse();
    installs
}
