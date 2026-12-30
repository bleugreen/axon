//! What only the macOS CLI knows: the daemon's socket, its launchd jobs, and the other two programs
//! in Axon.app that it hands a command to.

use axon_cli::{Failure, forward, print, report, status};
use axon_core::{
    DaemonReport, HealthPlatform, HealthReport, JobState, NotRunningHealth, PermissionState,
    RegistrationHealth, RegistrationMechanism, SessionHealth, health::reason,
};
use serde_json::{Value, json};
use std::{
    cmp::Ordering,
    env,
    ffi::{CStr, OsStr, OsString},
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::{ffi::OsStrExt, fs::PermissionsExt, net::UnixStream, process::CommandExt},
    path::{Component, Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant},
};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const DAEMON_LABEL: &str = "dev.axon.daemon";
const MENU_LABEL: &str = "dev.axon.menu";
const BUNDLE_IDENTIFIER: &str = "com.bleugreen.axon";
const ACCESSIBILITY: &str = "accessibility";
const SCREEN_RECORDING: &str = "screenRecording";
/// The Swift program that owns installing and supervising the launchd jobs, inside Axon.app.
const LIFECYCLE_HELPER: &str = "Contents/Resources/libexec/axon-lifecycle";
/// How long `status` waits for a daemon that accepted the connection. The first permission query
/// against a newly installed executable has been measured at several seconds.
const HEALTH_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_ANSWER_BYTES: u64 = 64 * 1_048_576;

pub fn main() -> i32 {
    let raw: Vec<OsString> = env::args_os().skip(1).collect();
    let arguments: Vec<String> = raw
        .iter()
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect();
    let verb = arguments.first().map(String::as_str);
    let rest = arguments.get(1..).unwrap_or_default();
    let socket = Socket::from_environment();
    let outcome = match verb {
        None | Some("start" | "setup" | "bootstrap" | "daemon") => Err(lifecycle(&raw)),
        Some("mcp") => Err(mcp(&raw)),
        Some("status") => status::run(
            rest,
            || current(&socket, &Jobs::installed()),
            |report| {
                let registered = report.registration.path.as_ref().map(PathBuf::from);
                // A daemon launched by hand runs without a registration.
                let serving = report.daemon.provenance.as_ref();
                let link = home().join(".local/bin/axon");
                let in_use: Vec<PathBuf> = registered
                    .into_iter()
                    .chain(serving.map(|daemon| PathBuf::from(&daemon.executable_path)))
                    .chain(env::current_exe().ok())
                    .chain([link])
                    .collect();
                orphans(&install_root(), &in_use)
            },
        ),
        Some("doctor") => {
            let (output, code) =
                status::doctor(&current(&socket, &Jobs::installed()), ACCESSIBILITY);
            if !output.is_empty() {
                print(&output);
            }
            return code;
        }
        Some("shutdown") => shutdown(&socket, &Jobs::installed()),
        Some("version" | "--version") => Ok(VERSION.into()),
        Some("help" | "--help" | "-h") => Ok(usage()),
        Some(verb) => match forward::run(verb, rest, |line, timeout| {
            socket.send(line, timeout).map_err(|error| error.message)
        }) {
            Some(outcome) => return report("axon", outcome),
            None => Err(Failure::usage(format!("unknown command: {verb}"))),
        },
    };
    report("axon", outcome)
}

fn usage() -> String {
    format!(
        "\
usage: axon [command]

embedding lifecycle:
  daemon install    register this Axon.app's daemon and menu to start at login, then wait for health
  daemon uninstall  stop the daemon and menu and remove both registrations
  daemon restart    restart the registered daemon and menu and wait for health
  shutdown          stop the daemon and menu, leaving both registrations in place
  status [--json]   describe daemon, registration, session, permissions, capabilities
  version           print the product version

`daemon install` registers the Axon.app this CLI is inside: its main executable as the
daemon (`dev.axon.daemon`), so permissions ride the app bundle and survive upgrades, and its
nested Axon Menu.app as the menu (`dev.axon.menu`). Run it from a permanent location. A CLI
outside Axon.app cannot install: the macOS daemon ships only inside the bundle.

commands:
  axon     start Axon and request permissions when needed
  doctor   report the running daemon's permissions
  mcp      run the daemon's MCP stdio facade (this Axon.app's Contents/MacOS/Axon mcp)
  start    register this Axon.app if needed, then start the daemon and its menu
  setup    start Axon and request permissions when needed
  permit   ask macOS to approve the running daemon identity
  {}",
        // Every verb this CLI accepts, `drag` included, though the macOS daemon refuses it.
        forward::usage("axon", |_| true).join("\n  ")
    )
}

// MARK: Handing the process over

/// Becomes the lifecycle helper, which reads the same arguments.
///
/// Exec, not spawn: an update runs `axon daemon install` as a launchd job, and the helper retires
/// that job only when launchd's pid for it is its own.
fn lifecycle(arguments: &[OsString]) -> Failure {
    let executable = match resolved_executable() {
        Ok(executable) => executable,
        Err(failure) => return failure,
    };
    let helper = enclosing_app(&executable).map(|app| app.join(LIFECYCLE_HELPER));
    match helper.filter(|helper| is_executable_file(helper)) {
        Some(helper) => replace_process(&helper, arguments),
        None => Failure::failed(format!(
            "starting and installing Axon needs a helper that ships inside Axon.app, and there is none \
             around this CLI ({}). Run Axon.app/Contents/Resources/bin/axon; from a source checkout, run \
             `swift run axon-lifecycle` with the same arguments.",
            executable.display()
        )),
    }
}

/// Becomes the daemon's MCP facade, the main executable of the Axon.app around this CLI. Only
/// Axon's own bundle will do: another one's main executable is some other program.
fn mcp(arguments: &[OsString]) -> Failure {
    let executable = match resolved_executable() {
        Ok(executable) => executable,
        Err(failure) => return failure,
    };
    match enclosing_app(&executable).and_then(|app| axon_main_executable(&app)) {
        Some(main) => replace_process(&main, arguments),
        None => Failure::failed(format!(
            "axon mcp runs the Axon daemon's MCP facade, which ships inside Axon.app, and this CLI \
             ({}) is not inside Axon.app. Run Axon.app/Contents/Resources/bin/axon mcp; from a \
             source checkout, run `cargo run -p axon-mac -- mcp` in rust/.",
            executable.display()
        )),
    }
}

/// Returns only when the program could not be run.
fn replace_process(program: &Path, arguments: &[OsString]) -> Failure {
    let error = Command::new(program).args(arguments).exec();
    Failure::failed(format!("could not run {}: {error}", program.display()))
}

/// The real file behind this process. `~/.local/bin/axon` and the Homebrew link are how people run
/// the CLI, macOS reports the link as the executable, and the bundle is around the file it leads to.
fn resolved_executable() -> Result<PathBuf, Failure> {
    env::current_exe()
        .and_then(fs::canonicalize)
        .map_err(|error| Failure::failed(format!("could not find this executable: {error}")))
}

fn enclosing_app(executable: &Path) -> Option<PathBuf> {
    executable
        .ancestors()
        .skip(1)
        .find(|directory| directory.extension().is_some_and(|value| value == "app"))
        .map(Path::to_path_buf)
}

fn axon_main_executable(app: &Path) -> Option<PathBuf> {
    let info = plist::Value::from_file(app.join("Contents/Info.plist")).ok()?;
    let info = info.as_dictionary()?;
    if info.get("CFBundleIdentifier")?.as_string()? != BUNDLE_IDENTIFIER {
        return None;
    }
    let name = info.get("CFBundleExecutable")?.as_string()?;
    Some(app.join("Contents/MacOS").join(name)).filter(|main| is_executable_file(main))
}

fn is_executable_file(path: &Path) -> bool {
    fs::metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

// MARK: The daemon's socket

struct Socket {
    path: PathBuf,
}

struct SocketError {
    /// Whether nothing accepted the connection, as opposed to something that then did not answer.
    absent: bool,
    message: String,
}

impl Socket {
    fn from_environment() -> Self {
        Self {
            path: env::var_os("AXON_SOCKET_PATH")
                .map_or_else(|| "/tmp/axon.sock".into(), PathBuf::from),
        }
    }

    fn endpoint(&self) -> String {
        self.path.display().to_string()
    }

    /// Sends one line and reads one back. `timeout` bounds each silence, not the whole answer.
    fn send(&self, line: &str, timeout: Duration) -> Result<String, SocketError> {
        let mut stream = UnixStream::connect(&self.path).map_err(|error| SocketError {
            absent: true,
            message: format!("could not connect to {}: {error}", self.path.display()),
        })?;
        let failed = |message: String| SocketError {
            absent: false,
            message,
        };
        stream
            .set_read_timeout(Some(timeout))
            .and_then(|()| stream.write_all(format!("{line}\n").as_bytes()))
            .map_err(|error| failed(format!("write failed: {error}")))?;
        let mut answer = Vec::new();
        BufReader::new(stream.take(MAX_ANSWER_BYTES))
            .read_until(b'\n', &mut answer)
            .map_err(|error| {
                failed(match error.kind() {
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => {
                        format!("the daemon did not answer within {}s", timeout.as_secs())
                    }
                    _ => format!("read failed: {error}"),
                })
            })?;
        if answer.pop() != Some(b'\n') {
            return Err(failed(if answer.len() as u64 + 1 >= MAX_ANSWER_BYTES {
                format!("the daemon's answer exceeded {MAX_ANSWER_BYTES} bytes")
            } else {
                "the daemon closed the connection before a full answer".into()
            }));
        }
        String::from_utf8(answer).map_err(|_| failed("the daemon's answer is not UTF-8".into()))
    }

    fn call(&self, method: &str, timeout: Duration) -> Result<String, SocketError> {
        let request = json!({"jsonrpc": "2.0", "id": method, "method": method});
        self.send(&request.to_string(), timeout)
    }
}

// MARK: launchd

/// `launchctl` with these arguments: its exit code, stdout and stderr.
type Launchctl = Box<dyn Fn(&[&str]) -> io::Result<(i32, String)>>;

/// The daemon and menu jobs as they are registered on disk, whichever copy of Axon is asking.
struct Jobs {
    agents: PathBuf,
    domain: String,
    launchctl: Launchctl,
}

impl Jobs {
    fn installed() -> Self {
        Self {
            agents: home().join("Library/LaunchAgents"),
            domain: format!("gui/{}", user_id()),
            launchctl: Box::new(|arguments| {
                let output = Command::new("/bin/launchctl").args(arguments).output()?;
                let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
                text.push_str(&String::from_utf8_lossy(&output.stderr));
                Ok((output.status.code().unwrap_or(-1), text))
            }),
        }
    }

    /// The program a job's plist runs, or `None` without a readable plist.
    fn program(&self, label: &str) -> Option<String> {
        let plist = plist::Value::from_file(self.agents.join(format!("{label}.plist"))).ok()?;
        let arguments = plist.as_dictionary()?.get("ProgramArguments")?;
        Some(arguments.as_array()?.first()?.as_string()?.to_owned())
    }

    fn state(&self, label: &str) -> JobState {
        let printed = (self.launchctl)(&["print", &format!("{}/{label}", self.domain)])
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
    fn registration(&self) -> RegistrationHealth {
        let mechanism = RegistrationMechanism::Launchd;
        let mut registration = match self.program(DAEMON_LABEL) {
            Some(path) => RegistrationHealth::present(mechanism, path),
            None => RegistrationHealth::absent(mechanism),
        };
        registration.jobs = Some(vec![self.state(DAEMON_LABEL), self.state(MENU_LABEL)]);
        registration
    }

    /// Unloads both jobs and leaves both plists. The menu goes first so that it never shows a daemon
    /// going away.
    fn unload(&self) -> Result<(), Failure> {
        for label in [MENU_LABEL, DAEMON_LABEL] {
            let (code, text) = (self.launchctl)(&["bootout", &format!("{}/{label}", self.domain)])
                .map_err(|error| Failure::failed(format!("could not run launchctl: {error}")))?;
            let missing =
                text.contains("No such process") || text.contains("Could not find service");
            if code != 0 && !missing {
                return Err(Failure::failed(format!(
                    "launchctl bootout {label} failed with exit code {code}: {}",
                    text.trim()
                )));
            }
        }
        Ok(())
    }
}

fn user_id() -> libc::uid_t {
    // SAFETY: getuid takes nothing and cannot fail.
    unsafe { libc::getuid() }
}

/// The user's home as Foundation's `NSHomeDirectory` finds it, because the lifecycle helper writes
/// the plists there: from the user record, ignoring `HOME`.
fn home() -> PathBuf {
    if let Some(fixed) = env::var_os("CFFIXED_USER_HOME") {
        return fixed.into();
    }
    // SAFETY: getpwuid returns null or a record valid until the next call, and this program has one
    // thread. The directory is copied before returning.
    unsafe {
        let record = libc::getpwuid(user_id());
        if record.is_null() || (*record).pw_dir.is_null() {
            return env::home_dir().unwrap_or_default();
        }
        let directory = CStr::from_ptr((*record).pw_dir);
        OsStr::from_bytes(directory.to_bytes()).into()
    }
}

// MARK: status and shutdown

/// The published document. A daemon that does not answer is a state to describe, not an error.
fn current(socket: &Socket, jobs: &Jobs) -> HealthReport {
    let registration = jobs.registration();
    let unavailable = |code: &str, detail: String, registration| {
        HealthReport::not_running(NotRunningHealth {
            version: VERSION.into(),
            platform: HealthPlatform::Macos,
            endpoint: socket.endpoint(),
            registration,
            session: session(),
            code,
            detail: Some(detail),
            // Only the daemon knows its grants, so each is ungranted for the reason it is unknown.
            permissions: [ACCESSIBILITY, SCREEN_RECORDING]
                .map(|name| PermissionState::ungranted(name, code, None))
                .into(),
        })
    };
    let answer = match socket.call("health", HEALTH_TIMEOUT) {
        Ok(answer) => answer,
        Err(error) => {
            let code = if error.absent {
                reason::DAEMON_NOT_RUNNING
            } else {
                reason::DAEMON_UNREACHABLE
            };
            return unavailable(code, error.message, registration);
        }
    };
    let mut answer: Value = match serde_json::from_str(&answer) {
        Ok(answer) => answer,
        Err(error) => {
            return unavailable(reason::DAEMON_UNREACHABLE, error.to_string(), registration);
        }
    };
    if let Some(error) = answer.get("error") {
        let message = error["message"].as_str().unwrap_or("unknown error").into();
        return unavailable(reason::DAEMON_UNREACHABLE, message, registration);
    }
    match serde_json::from_value::<DaemonReport>(answer["result"].take()) {
        Ok(report) => HealthReport::running(report, registration),
        Err(error) => HealthReport::incompatible(
            VERSION,
            HealthPlatform::Macos,
            socket.endpoint(),
            registration,
            session(),
            Some(error.to_string()),
        ),
    }
}

/// Stops the daemon and its menu and leaves both registrations.
///
/// The jobs are unloaded before the daemon is asked to exit, because launchd would otherwise restart
/// it between the two.
fn shutdown(socket: &Socket, jobs: &Jobs) -> Result<String, Failure> {
    let running = current(socket, jobs).daemon.process_id;
    jobs.unload()?;
    // Whatever still answers is a daemon launchd does not own.
    let _ = socket.call("shutdown", Duration::from_secs(2));
    let deadline = Instant::now() + Duration::from_secs(5);
    while socket.call("health", Duration::from_secs(1)).is_ok() {
        if Instant::now() >= deadline {
            return Err(Failure::failed(format!(
                "a daemon is still answering at {}",
                socket.endpoint()
            )));
        }
        thread::sleep(Duration::from_millis(50));
    }
    Ok(match running {
        Some(pid) => format!("stopped daemon (pid {pid}); registration left in place"),
        None => "no daemon was running; registration left in place".into(),
    })
}

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    fn SessionGetInfo(session: u32, session_id: *mut u32, attributes: *mut u32) -> i32;
}
const CALLER_SECURITY_SESSION: u32 = u32::MAX;
const SESSION_HAS_GRAPHIC_ACCESS: u32 = 0x10;
const SESSION_HAS_TTY: u32 = 0x20;

/// The login session this process is in, for when no daemon can report its own. Not a privacy-gated
/// call.
fn session() -> SessionHealth {
    let mut attributes = 0;
    // SAFETY: both pointers are valid or null, and null is documented as "not wanted".
    let status = unsafe {
        SessionGetInfo(
            CALLER_SECURITY_SESSION,
            std::ptr::null_mut(),
            &mut attributes,
        )
    };
    if status == 0 {
        classify_session(attributes)
    } else {
        SessionHealth::degraded(
            false,
            false,
            reason::UNKNOWN,
            Some(format!("SessionGetInfo failed with OSStatus {status}")),
        )
    }
}

/// Graphic access decides whether the desktop can be driven. An SSH login is a real session without
/// it, and is described as that.
fn classify_session(attributes: u32) -> SessionHealth {
    if attributes & SESSION_HAS_GRAPHIC_ACCESS != 0 {
        SessionHealth::usable(None)
    } else if attributes & SESSION_HAS_TTY != 0 {
        SessionHealth::degraded(
            true,
            false,
            reason::NO_GRAPHICAL_SESSION,
            Some(
                "This session has a terminal but no window server; no user is logged in at the console"
                    .into(),
            ),
        )
    } else {
        SessionHealth::degraded(
            false,
            false,
            reason::NOT_INTERACTIVE_SESSION,
            Some("This process is not running in a logged-in user session".into()),
        )
    }
}

// MARK: Side-by-side installs

fn install_root() -> PathBuf {
    home().join(".local/lib/axon")
}

/// The complete installs under `root` that hold none of the `in_use` programs, newest first.
/// `install.sh` writes the marker last, so a directory without one is not a finished install of
/// Axon's.
fn orphans(root: &Path, in_use: &[PathBuf]) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| is_version(&entry.file_name().to_string_lossy()))
        .map(|entry| entry.path())
        .filter(|path| {
            path.join(".axon-install-complete").exists() && path.join("Axon.app").exists()
        })
        .filter(|path| !in_use.iter().any(|program| is_inside(program, path)))
        .collect();
    found.sort_by(|left, right| newest_first(left, right));
    found
}

/// Whether `path` is in `directory`, by its spelling with `..` resolved or by where links lead. Either
/// is enough, because the answer keeps an install from being called safe to remove.
fn is_inside(path: &Path, directory: &Path) -> bool {
    let spelled = |path: &Path| {
        let mut resolved = PathBuf::new();
        for component in path.components() {
            match component {
                Component::ParentDir => {
                    resolved.pop();
                }
                Component::CurDir => {}
                _ => resolved.push(component),
            }
        }
        resolved
    };
    spelled(path).starts_with(spelled(directory))
        || matches!(
            (fs::canonicalize(path), fs::canonicalize(directory)),
            (Ok(path), Ok(directory)) if path.starts_with(&directory)
        )
}

fn is_version(name: &str) -> bool {
    name.starts_with(|first: char| first.is_ascii_digit())
        && name.contains('.')
        && name
            .chars()
            .all(|value| value.is_alphanumeric() || "._+-".contains(value))
}

fn newest_first(left: &Path, right: &Path) -> Ordering {
    let numbers = |path: &Path| -> Vec<u64> {
        path.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .split(|value: char| !value.is_ascii_digit())
            .filter_map(|part| part.parse().ok())
            .collect()
    };
    numbers(right).cmp(&numbers(left))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axon_core::exit_code;
    use std::{cell::RefCell, os::unix::net::UnixListener, rc::Rc};

    struct Fixture {
        root: tempfile::TempDir,
        calls: Rc<RefCell<Vec<String>>>,
    }

    impl Fixture {
        fn new() -> Self {
            Self {
                root: tempfile::tempdir().unwrap(),
                calls: Rc::default(),
            }
        }

        /// Jobs whose `launchctl` answers `print` for the labels in `loaded`, and `bootout` with
        /// `bootout`.
        fn jobs(
            &self,
            loaded: &'static [(&'static str, u32)],
            bootout: (i32, &'static str),
        ) -> Jobs {
            let calls = Rc::clone(&self.calls);
            Jobs {
                agents: self.root.path().into(),
                domain: "gui/501".into(),
                launchctl: Box::new(move |arguments| {
                    if arguments[0] == "bootout" {
                        calls.borrow_mut().push(arguments.join(" "));
                        return Ok((bootout.0, bootout.1.into()));
                    }
                    let label = arguments[1].rsplit('/').next().unwrap();
                    Ok(match loaded.iter().find(|(known, _)| *known == label) {
                        Some((_, pid)) => (0, format!("{label} = {{\n\tpid = {pid}\n}}\n")),
                        None => (113, "Could not find service".into()),
                    })
                }),
            }
        }

        fn register(&self, label: &str, program: &str, binary: bool) {
            let mut job = plist::Dictionary::new();
            job.insert(
                "ProgramArguments".into(),
                plist::Value::Array(vec![program.into(), "extra".into()]),
            );
            let path = self.root.path().join(format!("{label}.plist"));
            let job = plist::Value::Dictionary(job);
            if binary {
                job.to_file_binary(path).unwrap();
            } else {
                job.to_file_xml(path).unwrap();
            }
        }

        fn socket(&self) -> Socket {
            Socket {
                path: self.root.path().join("d.sock"),
            }
        }

        /// A daemon that gives each of `answers` to one connection, then stops listening.
        fn daemon(&self, answers: Vec<String>) -> thread::JoinHandle<Vec<String>> {
            let path = self.socket().path;
            let listener = UnixListener::bind(&path).unwrap();
            thread::spawn(move || {
                let mut seen = Vec::new();
                for (index, answer) in answers.iter().enumerate() {
                    let (mut stream, _) = listener.accept().unwrap();
                    if index + 1 == answers.len() {
                        fs::remove_file(&path).unwrap();
                    }
                    let mut line = String::new();
                    BufReader::new(stream.try_clone().unwrap())
                        .read_line(&mut line)
                        .unwrap();
                    seen.push(line);
                    stream.write_all(answer.as_bytes()).unwrap();
                }
                seen
            })
        }
    }

    fn health() -> String {
        let report = json!({
            "version": "9.9.9", "platform": "macos", "ready": true, "processId": 77,
            "endpoint": "/tmp/x", "session": {"interactive": true, "graphical": true},
            "permissions": [], "capabilities": []
        });
        format!(
            "{}\n",
            json!({"jsonrpc": "2.0", "id": "health", "result": report})
        )
    }

    #[test]
    fn registration_comes_from_the_plists_and_jobs_from_launchctl() {
        for binary in [false, true] {
            let fixture = Fixture::new();
            fixture.register(DAEMON_LABEL, "/A.app/Contents/MacOS/Axon", binary);
            let jobs = fixture.jobs(&[(DAEMON_LABEL, 77)], (0, ""));
            let registration = jobs.registration();
            assert!(registration.registered);
            assert_eq!(
                registration.path.as_deref(),
                Some("/A.app/Contents/MacOS/Axon")
            );
            assert_eq!(
                registration.jobs.unwrap(),
                [
                    JobState {
                        label: DAEMON_LABEL.into(),
                        loaded: true,
                        process_id: Some(77),
                        path: Some("/A.app/Contents/MacOS/Axon".into()),
                    },
                    JobState {
                        label: MENU_LABEL.into(),
                        loaded: false,
                        process_id: None,
                        path: None,
                    },
                ]
            );
        }
    }

    #[test]
    fn status_tells_absent_unreachable_and_incompatible_daemons_apart() {
        let fixture = Fixture::new();
        let report = current(&fixture.socket(), &fixture.jobs(&[], (0, "")));
        assert!(!report.daemon.running);
        assert_eq!(
            report.daemon.reason.as_deref(),
            Some(reason::DAEMON_NOT_RUNNING)
        );
        assert_eq!(report.permissions.len(), 2);
        assert_eq!(
            report.registration.reason.as_deref(),
            Some(reason::NOT_REGISTERED)
        );

        for (answer, running, code) in [
            ("", false, reason::DAEMON_UNREACHABLE),
            ("not json\n", false, reason::DAEMON_UNREACHABLE),
            (
                "{\"error\":{\"code\":1,\"message\":\"no\"}}\n",
                false,
                reason::DAEMON_UNREACHABLE,
            ),
            ("{\"result\":{\"ok\":true}}\n", true, reason::VERSION_SKEW),
        ] {
            let fixture = Fixture::new();
            let daemon = fixture.daemon(vec![answer.into()]);
            let report = current(&fixture.socket(), &fixture.jobs(&[], (0, "")));
            daemon.join().unwrap();
            assert_eq!(report.daemon.running, running, "{answer:?}");
            assert_eq!(report.daemon.reason.as_deref(), Some(code), "{answer:?}");
        }
    }

    #[test]
    fn shutdown_unloads_the_menu_then_the_daemon_and_keeps_both_plists() {
        let fixture = Fixture::new();
        fixture.register(DAEMON_LABEL, "/A", false);
        fixture.register(MENU_LABEL, "/M", false);
        let daemon = fixture.daemon(vec![health(), health()]);
        let jobs = fixture.jobs(&[], (3, "Boot-out failed: 3: No such process"));
        assert_eq!(
            shutdown(&fixture.socket(), &jobs).unwrap(),
            "stopped daemon (pid 77); registration left in place"
        );
        assert_eq!(
            *fixture.calls.borrow(),
            [
                "bootout gui/501/dev.axon.menu",
                "bootout gui/501/dev.axon.daemon"
            ]
        );
        assert!(jobs.program(DAEMON_LABEL).is_some() && jobs.program(MENU_LABEL).is_some());
        assert!(daemon.join().unwrap()[1].contains("\"shutdown\""));
    }

    #[test]
    fn shutdown_with_nothing_running_is_a_success() {
        let fixture = Fixture::new();
        assert_eq!(
            shutdown(&fixture.socket(), &fixture.jobs(&[], (0, ""))).unwrap(),
            "no daemon was running; registration left in place"
        );
    }

    #[test]
    fn a_refused_bootout_stops_before_the_daemon_is_asked_to_exit() {
        let fixture = Fixture::new();
        let jobs = fixture.jobs(&[], (1, "Operation not permitted"));
        let failure = shutdown(&fixture.socket(), &jobs).unwrap_err();
        assert_eq!(failure.code, exit_code::FAILURE);
        assert!(
            failure.message.contains("Operation not permitted"),
            "{failure:?}"
        );
        assert_eq!(fixture.calls.borrow().len(), 1);
    }

    #[test]
    fn a_daemon_that_goes_silent_times_out() {
        let fixture = Fixture::new();
        let _listener = UnixListener::bind(fixture.socket().path).unwrap();
        let error = fixture
            .socket()
            .call("health", Duration::from_millis(50))
            .err()
            .unwrap();
        assert!(!error.absent);
        assert!(
            error.message.contains("did not answer"),
            "{}",
            error.message
        );
    }

    #[test]
    fn sessions_are_classified_by_graphic_access_then_terminal() {
        let console = classify_session(SESSION_HAS_GRAPHIC_ACCESS | SESSION_HAS_TTY);
        assert!(console.interactive && console.graphical && console.reason.is_none());
        let ssh = classify_session(SESSION_HAS_TTY);
        assert!(ssh.interactive && !ssh.graphical);
        assert_eq!(ssh.reason.as_deref(), Some(reason::NO_GRAPHICAL_SESSION));
        let service = classify_session(0);
        assert!(!service.interactive && !service.graphical);
        assert_eq!(
            service.reason.as_deref(),
            Some(reason::NOT_INTERACTIVE_SESSION)
        );
    }

    #[test]
    fn orphans_are_finished_installs_nothing_points_at_newest_first() {
        let fixture = Fixture::new();
        let root = fixture.root.path();
        for (name, finished) in [
            ("0.3.4", true),
            ("0.3.10", true),
            ("0.4.0", true),
            ("0.3.9", false),
            ("bin", true),
        ] {
            fs::create_dir_all(root.join(name).join("Axon.app")).unwrap();
            if finished {
                fs::write(root.join(name).join(".axon-install-complete"), name).unwrap();
            }
        }
        std::os::unix::fs::symlink(root.join("0.4.0"), root.join("current")).unwrap();
        fs::create_dir_all(root.join("0.4.0/Axon.app/Contents/MacOS")).unwrap();
        fs::write(root.join("0.4.0/Axon.app/Contents/MacOS/Axon"), "").unwrap();
        // launchd runs the same program however its plist spells the path.
        for spelling in ["0.4.0", "0.3.4/../0.4.0", "missing/../0.4.0", "current"] {
            let registered = root.join(spelling).join("Axon.app/Contents/MacOS/Axon");
            assert_eq!(
                orphans(root, &[registered]),
                [root.join("0.3.10"), root.join("0.3.4")],
                "{spelling}"
            );
        }
        // Nothing registered: the running CLI and the link on PATH each keep their install.
        let running = root.join("0.3.10/Axon.app/Contents/Resources/bin/axon");
        let link = root.join("axon");
        std::os::unix::fs::symlink(root.join("0.4.0/Axon.app/Contents/MacOS/Axon"), &link).unwrap();
        assert_eq!(orphans(root, &[running, link]), [root.join("0.3.4")]);
        assert!(orphans(&root.join("missing"), &[]).is_empty());
    }
}
