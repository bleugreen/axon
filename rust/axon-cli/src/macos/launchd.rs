//! Axon's launchd jobs: the plists that register them, and the `launchctl` calls that load them.

use super::{home, user_id};
use axon_cli::Failure;
use axon_core::{JobState, RegistrationHealth, RegistrationMechanism};
use std::{
    collections::BTreeMap,
    fs::{self, File, Permissions},
    io::{self, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
};

pub(super) const DAEMON_LABEL: &str = "dev.axon.daemon";
pub(super) const MENU_LABEL: &str = "dev.axon.menu";
/// The one-shot job a menu starts to finish an update. It runs `axon daemon install`.
pub(super) const UPDATER_LABEL: &str = "dev.axon.updater";

/// Tells the bundle's main executable that launchd restarts it, so it serves instead of running
/// `axon start`.
pub(super) const MANAGED_KEY: &str = "AXON_DAEMON_MANAGED_BY_LAUNCHD";
/// What a registration carries over from the environment `daemon install` ran in.
const CARRIED_KEYS: [&str; 3] = [
    "AXON_VISUAL_OVERLAY",
    "AXON_VISUAL_OVERLAY_DELAY_MS",
    "AXON_VISUAL_OVERLAY_WAIT",
];
pub(super) const MENU_EXECUTABLE: &str =
    "Contents/Library/Applications/Axon Menu.app/Contents/MacOS/AxonMenu";

/// A job as `daemon install` registers it.
///
/// The daemon and the menu are separate jobs so that each is its own responsible process, and
/// neither inherits the other's privacy attribution.
pub(super) struct Job {
    pub(super) label: &'static str,
    pub(super) program: String,
    log_name: &'static str,
    environment: BTreeMap<&'static str, String>,
    keep_alive: &'static str,
}

impl Job {
    /// `main` is the bundle's main executable, never the CLI: macOS records a privacy grant against
    /// the bundle identity of a bundle's main executable, which survives upgrades, and against the
    /// absolute path of anything else, which does not.
    pub(super) fn daemon(
        main: &str,
        socket: &str,
        environment: impl Fn(&str) -> Option<String>,
    ) -> Self {
        let mut carried: BTreeMap<_, _> = CARRIED_KEYS
            .iter()
            .filter_map(|key| Some((*key, environment(key)?)))
            .collect();
        carried.insert("AXON_SOCKET_PATH", socket.into());
        carried.insert(MANAGED_KEY, "1".into());
        Self {
            label: DAEMON_LABEL,
            program: main.into(),
            log_name: "daemon",
            environment: carried,
            // Any exit is a failure to recover from.
            keep_alive: "<true/>",
        }
    }

    pub(super) fn menu(app: &str, socket: &str) -> Self {
        Self {
            label: MENU_LABEL,
            program: format!("{app}/{MENU_EXECUTABLE}"),
            log_name: "menu",
            environment: BTreeMap::from([("AXON_SOCKET_PATH", socket.into())]),
            // Quit exits 0 and means it; a crash brings the menu back.
            keep_alive: "<dict>\n\t\t<key>SuccessfulExit</key>\n\t\t<false/>\n\t</dict>",
        }
    }

    /// The plist, byte for byte as Foundation wrote it for earlier releases, so that registering the
    /// same install again changes nothing. The `plist` crate escapes quotes and leaves off the last
    /// newline, which Foundation does not. One thing is not copied: Foundation decomposed accented
    /// characters in paths, and a path here stays as the file system spells it.
    fn plist(&self, logs: &str) -> String {
        let environment: String = self
            .environment
            .iter()
            .map(|(key, value)| {
                format!(
                    "\t\t<key>{key}</key>\n\t\t<string>{}</string>\n",
                    escape(value)
                )
            })
            .collect();
        let (label, keep_alive, name) = (self.label, self.keep_alive, self.log_name);
        let (program, logs) = (escape(&self.program), escape(logs));
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
             <plist version=\"1.0\">\n\
             <dict>\n\
             \t<key>EnvironmentVariables</key>\n\
             \t<dict>\n\
             {environment}\
             \t</dict>\n\
             \t<key>KeepAlive</key>\n\
             \t{keep_alive}\n\
             \t<key>Label</key>\n\
             \t<string>{label}</string>\n\
             \t<key>LimitLoadToSessionType</key>\n\
             \t<string>Aqua</string>\n\
             \t<key>ProcessType</key>\n\
             \t<string>Interactive</string>\n\
             \t<key>ProgramArguments</key>\n\
             \t<array>\n\
             \t\t<string>{program}</string>\n\
             \t</array>\n\
             \t<key>RunAtLoad</key>\n\
             \t<true/>\n\
             \t<key>StandardErrorPath</key>\n\
             \t<string>{logs}/{name}.err.log</string>\n\
             \t<key>StandardOutPath</key>\n\
             \t<string>{logs}/{name}.out.log</string>\n\
             </dict>\n\
             </plist>\n"
        )
    }
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// `launchctl` with these arguments: its exit code, and its stdout and stderr together.
pub(super) type Launchctl = Box<dyn Fn(&[&str]) -> io::Result<(i32, String)>>;

/// The jobs as they are registered on disk, whichever copy of Axon is asking.
pub(super) struct Jobs {
    pub(super) agents: PathBuf,
    pub(super) logs: PathBuf,
    pub(super) domain: String,
    pub(super) launchctl: Launchctl,
}

impl Jobs {
    pub(super) fn installed() -> Self {
        Self {
            agents: home().join("Library/LaunchAgents"),
            logs: home().join("Library/Logs/Axon"),
            domain: format!("gui/{}", user_id()),
            launchctl: Box::new(|arguments| {
                let output = Command::new("/bin/launchctl").args(arguments).output()?;
                let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
                text.push_str(&String::from_utf8_lossy(&output.stderr));
                Ok((output.status.code().unwrap_or(-1), text))
            }),
        }
    }

    pub(super) fn plist_path(&self, label: &str) -> PathBuf {
        self.agents.join(format!("{label}.plist"))
    }

    pub(super) fn is_registered(&self, label: &str) -> bool {
        self.plist_path(label).exists()
    }

    pub(super) fn plist(&self, label: &str) -> Option<plist::Dictionary> {
        plist::Value::from_file(self.plist_path(label))
            .ok()?
            .into_dictionary()
    }

    /// The program a job's plist runs, or `None` without a readable plist.
    pub(super) fn program(&self, label: &str) -> Option<String> {
        let plist = self.plist(label)?;
        let arguments = plist.get("ProgramArguments")?;
        Some(arguments.as_array()?.first()?.as_string()?.to_owned())
    }

    pub(super) fn state(&self, label: &str) -> JobState {
        let printed = (self.launchctl)(&["print", &self.target(label)])
            .ok()
            .filter(|(code, _)| *code == 0);
        JobState {
            label: label.into(),
            loaded: printed.is_some(),
            process_id: printed.and_then(|(_, text)| {
                text.lines()
                    .find_map(|line| line.trim().strip_prefix("pid = "))
                    .and_then(|pid| pid.trim().parse().ok())
            }),
            path: self.program(label),
        }
    }

    /// The registration is the daemon's; the menu appears only among the jobs.
    pub(super) fn registration(&self) -> RegistrationHealth {
        let mechanism = RegistrationMechanism::Launchd;
        let mut registration = match self.program(DAEMON_LABEL) {
            Some(path) => RegistrationHealth::present(mechanism, path),
            None => RegistrationHealth::absent(mechanism),
        };
        registration.jobs = Some(vec![self.state(DAEMON_LABEL), self.state(MENU_LABEL)]);
        registration
    }

    /// Writes the job's plist without loading it.
    pub(super) fn register(&self, job: &Job) -> Result<(), Failure> {
        let logs = self.logs.to_str().ok_or_else(|| {
            Failure::failed(format!("{} is not valid UTF-8", self.logs.display()))
        })?;
        for directory in [&self.agents, &self.logs] {
            fs::create_dir_all(directory).map_err(|error| {
                Failure::failed(format!("could not create {}: {error}", directory.display()))
            })?;
        }
        self.write(job.label, job.plist(logs).as_bytes())
    }

    /// Replaces the plist in one step, so launchd never reads half of one.
    pub(super) fn write(&self, label: &str, contents: &[u8]) -> Result<(), Failure> {
        let path = self.plist_path(label);
        // Not named `.plist`: launchd loads every file in this directory that is.
        let staged = self
            .agents
            .join(format!(".{label}.{}.staged", std::process::id()));
        write_and_rename(&staged, &path, contents).map_err(|error| {
            let _ = fs::remove_file(&staged);
            Failure::failed(format!("could not write {}: {error}", path.display()))
        })
    }

    /// Removes the plist, if there is one, without unloading the job.
    pub(super) fn remove(&self, label: &str) -> Result<(), Failure> {
        let path = self.plist_path(label);
        match fs::remove_file(&path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(Failure::failed(format!(
                "could not remove {}: {error}",
                path.display()
            ))),
            _ => Ok(()),
        }
    }

    /// Loads the plist on disk. A stale load of the same label makes launchd refuse, so a refusal is
    /// answered by unloading and trying once more.
    pub(super) fn load(&self, label: &str) -> Result<(), Failure> {
        let path = self.plist_path(label);
        let path = path.to_string_lossy();
        let bootstrap = ["bootstrap", self.domain.as_str(), &path];
        if self.launchctl(&bootstrap)?.0 == 0 {
            return Ok(());
        }
        self.launchctl(&["bootout", &self.target(label)])?;
        let (code, text) = self.launchctl(&bootstrap)?;
        succeeded("bootstrap", label, code, &text)
    }

    /// Unloads the job and leaves its plist. A job that is not loaded is already unloaded.
    pub(super) fn unload(&self, label: &str) -> Result<(), Failure> {
        let (code, text) = self.launchctl(&["bootout", &self.target(label)])?;
        if text.contains("No such process") || text.contains("Could not find service") {
            return Ok(());
        }
        succeeded("bootout", label, code, &text)
    }

    /// Unloads both jobs and leaves both plists. The menu goes first so that it never shows a daemon
    /// going away.
    pub(super) fn unload_all(&self) -> Result<(), Failure> {
        self.unload(MENU_LABEL)?;
        self.unload(DAEMON_LABEL)
    }

    /// Starts a loaded job that is not running.
    pub(super) fn kickstart(&self, label: &str) -> Result<(), Failure> {
        let (code, text) = self.launchctl(&["kickstart", &self.target(label)])?;
        succeeded("kickstart", label, code, &text)
    }

    fn target(&self, label: &str) -> String {
        format!("{}/{label}", self.domain)
    }

    fn launchctl(&self, arguments: &[&str]) -> Result<(i32, String), Failure> {
        (self.launchctl)(arguments)
            .map_err(|error| Failure::failed(format!("could not run launchctl: {error}")))
    }
}

fn succeeded(verb: &str, label: &str, code: i32, text: &str) -> Result<(), Failure> {
    if code == 0 {
        return Ok(());
    }
    Err(Failure::failed(format!(
        "launchctl {verb} {label} failed with exit code {code}: {}",
        text.trim()
    )))
}

fn write_and_rename(staged: &Path, path: &Path, contents: &[u8]) -> io::Result<()> {
    let mut file = File::create(staged)?;
    file.write_all(contents)?;
    // launchd refuses a plist its group can write, which a permissive umask would make.
    file.set_permissions(Permissions::from_mode(0o644))?;
    file.sync_all()?;
    fs::rename(staged, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    const APP: &str = "/Users/axon/.local/lib/axon/0.4.1/Axon.app";
    const ODD: &str = "/Users/axon/R&D <new> \"q\" 'é' 100%/Axon.app";
    const LOGS: &str = "/Users/axon/Library/Logs/Axon";

    fn fixture(name: &str) -> String {
        let directory = concat!(env!("CARGO_MANIFEST_DIR"), "/../../schema/fixtures/launchd");
        fs::read_to_string(format!("{directory}/{name}.plist")).unwrap()
    }

    fn daemon(app: &str, environment: &[(&str, &str)]) -> Job {
        Job::daemon(
            &format!("{app}/Contents/MacOS/Axon"),
            "/tmp/axon.sock",
            |key| {
                let found = environment.iter().find(|(name, _)| *name == key)?;
                Some(found.1.into())
            },
        )
    }

    #[test]
    fn plists_are_the_bytes_0_4_1_wrote() {
        let overlay = [
            ("AXON_VISUAL_OVERLAY", "1"),
            ("AXON_VISUAL_OVERLAY_DELAY_MS", "500"),
            ("AXON_VISUAL_OVERLAY_WAIT", "0"),
            ("UNRELATED", "ignored"),
        ];
        for (name, job) in [
            ("daemon", daemon(APP, &[])),
            ("daemon-overlay", daemon(APP, &overlay)),
            ("daemon-odd-path", daemon(ODD, &[])),
            ("menu", Job::menu(APP, "/tmp/axon.sock")),
            ("menu-odd-path", Job::menu(ODD, "/tmp/axon.sock")),
        ] {
            let written = fixture(name).replace("e\u{301}", "é");
            assert_eq!(job.plist(LOGS), written, "{name}");
        }
    }

    #[test]
    fn a_written_plist_replaces_the_old_one_whole_and_is_not_group_writable() {
        let root = tempfile::tempdir().unwrap();
        let jobs = Jobs {
            agents: root.path().join("LaunchAgents"),
            logs: root.path().join("Logs"),
            domain: "gui/501".into(),
            launchctl: Box::new(|_| panic!("registering loads nothing")),
        };
        jobs.register(&daemon(APP, &[])).unwrap();
        jobs.register(&daemon(ODD, &[])).unwrap();
        assert_eq!(
            jobs.program(DAEMON_LABEL).unwrap(),
            format!("{ODD}/Contents/MacOS/Axon")
        );
        assert!(jobs.logs.is_dir());
        let entries: Vec<_> = fs::read_dir(&jobs.agents)
            .unwrap()
            .map(|entry| entry.unwrap())
            .collect();
        assert_eq!(entries.len(), 1, "nothing staged is left behind");
        let mode = entries[0].metadata().unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o644);
    }
}
