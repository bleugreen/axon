//! Runs the real `axon` against a fake daemon and inside a fake Axon.app.
//!
//! Nothing here may get as far as changing a launchd job: these run on machines with an installed Axon,
//! and launchd knows its jobs by label whatever home the test sets. So no `shutdown`, no
//! `daemon uninstall`, and only calls to `install`, `restart` and `start` that are refused first.
//! What those do is tested in `src/macos/supervision.rs`, against a launchd that is not real.
#![cfg(target_os = "macos")]

use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::{fs::PermissionsExt, fs::symlink, net::UnixListener},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    thread,
};

const AXON: &str = env!("CARGO_BIN_EXE_axon");
const TARGET: &str = r#"{"app":"Notes","name":"main/submit"}"#;

fn temporary() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

fn axon(program: impl AsRef<Path>, root: &Path, arguments: &[&str]) -> Command {
    let mut command = Command::new(program.as_ref());
    command
        .args(arguments)
        .env_clear()
        .env("CFFIXED_USER_HOME", root)
        .env("PATH", "/usr/bin:/bin")
        .env("AXON_SOCKET_PATH", root.join("d.sock"));
    command
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap()
}

/// A daemon under `root` that gives one answer. Joining it returns the request it read.
fn daemon(root: &Path, answer: &str) -> thread::JoinHandle<Value> {
    let listener = UnixListener::bind(root.join("d.sock")).unwrap();
    let answer = answer.to_owned();
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut line = String::new();
        BufReader::new(stream.try_clone().unwrap())
            .read_line(&mut line)
            .unwrap();
        stream.write_all(answer.as_bytes()).unwrap();
        serde_json::from_str(&line).unwrap()
    })
}

/// Runs `axon` against a daemon that gives one answer. Returns the request it read and the output.
fn against(arguments: &[&str], answer: &str) -> (Value, Output) {
    let root = temporary();
    let daemon = daemon(root.path(), answer);
    let output = axon(AXON, root.path(), arguments).output().unwrap();
    (daemon.join().unwrap(), output)
}

#[test]
fn every_forwarder_sends_its_method_and_prints_the_answer() {
    let answer = json!({"jsonrpc": "2.0", "id": "x", "result": {"path": "menu/file/new"}});
    for (arguments, params) in [
        (
            &["wait_for_stability", "Notes"][..],
            json!({"app": "Notes"}),
        ),
        (
            &["wait_for_value", TARGET, "--equals", "done"],
            json!({"target": {"app": "Notes", "name": "main/submit"}, "equals": "done"}),
        ),
        (
            &["click", TARGET],
            json!({"target": {"app": "Notes", "name": "main/submit"}}),
        ),
        (
            &["invoke", TARGET, "AXPress"],
            json!({"target": {"app": "Notes", "name": "main/submit"}, "name": "AXPress"}),
        ),
        (
            &["type", TARGET, "a", "b"],
            json!({"target": {"app": "Notes", "name": "main/submit"}, "value": "a b"}),
        ),
        (&["keyboard", "--key", "Return"], json!({"key": "Return"})),
        (&["scroll", "--dy", "-40"], json!({"deltaY": -40.0})),
        (&["drag", "a", "b"], json!({"from": "a", "to": "b"})),
        (&["permit"], Value::Null),
    ] {
        let (request, output) = against(arguments, &format!("{answer}\n"));
        assert_eq!(request["method"], arguments[0]);
        assert_eq!(request["params"], params, "{arguments:?}");
        assert!(output.status.success(), "{arguments:?}");
        assert_eq!(
            serde_json::from_slice::<Value>(&output.stdout).unwrap(),
            answer
        );
    }
}

#[test]
fn a_daemon_error_fails_every_verb_and_only_look_does_not_print_the_answer() {
    let answer =
        "{\"jsonrpc\":\"2.0\",\"id\":\"x\",\"error\":{\"code\":-1,\"message\":\"no such app\"}}\n";
    let (_, look) = against(&["look", "Nope"], answer);
    assert_eq!(look.status.code(), Some(1));
    assert_eq!(text(&look.stderr), "axon: no such app\n");
    assert!(look.stdout.is_empty());

    let (_, click) = against(&["click", TARGET], answer);
    assert_eq!(click.status.code(), Some(1));
    assert_eq!(
        serde_json::from_slice::<Value>(&click.stdout).unwrap(),
        serde_json::from_str::<Value>(answer).unwrap()
    );
    assert_eq!(text(&click.stderr), "");
}

#[test]
fn an_answer_that_reports_no_success_is_printed_and_exits_3() {
    for (arguments, result) in [
        (
            &["click", TARGET][..],
            json!({"success": false, "dispatchSuccess": false, "delivery": null}),
        ),
        (
            &["wait_for_stability", "Notes"],
            json!({"wait": {"success": false, "status": "timeout"}}),
        ),
    ] {
        let answer = json!({"jsonrpc": "2.0", "id": "x", "result": result});
        let (_, output) = against(arguments, &format!("{answer}\n"));
        assert_eq!(output.status.code(), Some(3), "{arguments:?}");
        assert_eq!(
            serde_json::from_slice::<Value>(&output.stdout).unwrap(),
            answer
        );
        assert_eq!(text(&output.stderr), "");
    }
}

#[test]
fn usage_and_transport_failures_have_their_own_exit_codes() {
    let root = temporary();
    for (arguments, code, message) in [
        (&["click"][..], 2, "axon: click requires a target"),
        (
            &["refresh-secrets"],
            2,
            "axon: unknown command: refresh-secrets",
        ),
        (
            &["status", "--yaml"],
            2,
            "axon: unexpected status argument: --yaml",
        ),
        (&["look"], 1, "axon: could not connect to "),
        (&["update"], 2, "axon: update requires check or install"),
        (
            &["update", "install"],
            1,
            "axon: axon update replaces the Axon.app around it",
        ),
    ] {
        let output = axon(AXON, root.path(), arguments).output().unwrap();
        assert_eq!(output.status.code(), Some(code), "{arguments:?}");
        let stderr = text(&output.stderr);
        assert!(stderr.starts_with(message), "{stderr}");
        assert!(output.stdout.is_empty());
    }
    let (_, closed) = against(&["look"], "");
    assert_eq!(closed.status.code(), Some(1));
    assert!(text(&closed.stderr).contains("closed the connection"));
}

#[test]
fn status_and_doctor_describe_a_machine_without_a_daemon() {
    let root = temporary();
    let status = axon(AXON, root.path(), &["status", "--json"])
        .output()
        .unwrap();
    assert!(status.status.success());
    let document: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(document["schemaVersion"], "health-v1");
    assert_eq!(document["daemon"]["reason"], "daemon-not-running");
    assert_eq!(document["registration"]["registered"], false);
    assert_eq!(
        document["registration"]["jobs"].as_array().unwrap().len(),
        2
    );

    let doctor = axon(AXON, root.path(), &["doctor"]).output().unwrap();
    assert_eq!(doctor.status.code(), Some(1));
    assert_eq!(
        text(&doctor.stdout),
        "Daemon: not running (daemon-not-running)\n"
    );
}

#[test]
fn a_reader_that_leaves_early_ends_the_command_quietly() {
    let root = temporary();
    let mut child = axon(AXON, root.path(), &["help"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    assert_eq!(text(&output.stderr), "");

    let listener = UnixListener::bind(root.path().join("d.sock")).unwrap();
    let mut child = axon(AXON, root.path(), &["click", TARGET])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    let (mut stream, _) = listener.accept().unwrap();
    let mut line = String::new();
    BufReader::new(stream.try_clone().unwrap())
        .read_line(&mut line)
        .unwrap();
    stream
        .write_all(b"{\"result\":{\"dispatchSuccess\":false}}\n")
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(3));
    assert_eq!(text(&output.stderr), "");
}

/// An Axon.app without a menu, whose main executable reports how it was run, with the real CLI in it.
fn fake_app(root: &Path, identifier: &str) -> PathBuf {
    let app = root.join("Axon.app");
    for directory in ["MacOS", "Resources/bin"] {
        fs::create_dir_all(app.join("Contents").join(directory)).unwrap();
    }
    fs::write(
        app.join("Contents/Info.plist"),
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><plist version=\"1.0\"><dict>\
             <key>CFBundleIdentifier</key><string>{identifier}</string>\
             <key>CFBundleExecutable</key><string>Axon</string></dict></plist>"
        ),
    )
    .unwrap();
    let script =
        "#!/bin/sh\nprintf '%s\\n' \"$0\" \"$$\" \"$*\" \"$AXON_SOCKET_PATH\"\ncat\nexit 7\n";
    let main = app.join("Contents/MacOS/Axon");
    fs::write(&main, script).unwrap();
    fs::set_permissions(&main, fs::Permissions::from_mode(0o755)).unwrap();
    let cli = app.join("Contents/Resources/bin/axon");
    fs::copy(AXON, &cli).unwrap();
    cli
}

/// The CLI by its own path, through a link, and through a link to a link, as `~/.local/bin/axon` and
/// Homebrew's link reach it.
fn ways_to_run(root: &Path, cli: &Path) -> Vec<PathBuf> {
    let bin = root.join("bin");
    fs::create_dir_all(&bin).unwrap();
    symlink(cli, bin.join("axon")).unwrap();
    symlink("axon", bin.join("axon-again")).unwrap();
    vec![cli.into(), bin.join("axon"), bin.join("axon-again")]
}

/// The menu shows where the login item points by reading `registration.path`, and nothing else, from
/// this document (`Sources/AxonMenuApp/RegistrationReader.swift`).
#[test]
fn status_json_says_where_the_registration_points() {
    let root = temporary();
    let agents = root.path().join("Library/LaunchAgents");
    fs::create_dir_all(&agents).unwrap();
    let fixture = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../schema/fixtures/launchd/daemon.plist"
    );
    fs::copy(fixture, agents.join("dev.axon.daemon.plist")).unwrap();
    let output = axon(AXON, root.path(), &["status", "--json"])
        .output()
        .unwrap();
    let document: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        document["registration"]["path"],
        "/Users/axon/.local/lib/axon/0.4.1/Axon.app/Contents/MacOS/Axon"
    );
}

#[test]
fn unregistered_status_never_calls_the_install_in_use_safe_to_remove() {
    let root = temporary();
    let installs = root.path().join(".local/lib/axon");
    let [unused, running, linked] = ["0.3.0", "0.4.0", "0.5.0"].map(|version| {
        let install = installs.join(version);
        let cli = fake_app(&install, "com.bleugreen.axon");
        fs::write(install.join(".axon-install-complete"), version).unwrap();
        (install, cli)
    });
    let bin = root.path().join(".local/bin");
    fs::create_dir_all(&bin).unwrap();
    let link = bin.join("axon");
    symlink(&linked.1, &link).unwrap();

    let removable = |program: &Path| -> Vec<PathBuf> {
        let output = axon(program, root.path(), &["status"]).output().unwrap();
        assert!(output.status.success());
        text(&output.stdout)
            .lines()
            .filter_map(|line| line.trim().strip_suffix(" (safe to remove)"))
            .map(PathBuf::from)
            .collect()
    };
    assert_eq!(removable(&running.1), [unused.0.as_path()]);
    assert_eq!(removable(&link), [running.0.as_path(), &unused.0]);

    // A daemon launched by hand from the install nothing else uses.
    let health = json!({"jsonrpc": "2.0", "id": "health", "result": {
        "version": "0.3.0", "platform": "macos", "ready": true, "processId": 77,
        "endpoint": "/tmp/x", "session": {"interactive": true, "graphical": true},
        "permissions": [], "capabilities": [],
        "provenance": {
            "backend": "rust-axon-mac", "processId": 77, "version": "0.3.0",
            "executablePath": unused.0.join("Axon.app/Contents/MacOS/Axon"),
        },
    }});
    let daemon = daemon(root.path(), &format!("{health}\n"));
    assert_eq!(removable(&link), [running.0]);
    daemon.join().unwrap();
}

/// What `axon update install` leaves behind: the new bundle in place, and the daemon it replaced still
/// running.
#[test]
fn status_names_an_update_the_daemon_is_not_running_yet() {
    let root = temporary();
    // As the updater of a version folder leaves it.
    let [old, new] = [
        ("0.4.2", ".local/lib/axon/0.4.2"),
        ("0.4.3", "Applications"),
    ]
    .map(|(version, folder)| {
        let install = root.path().join(folder);
        let cli = fake_app(&install, "com.bleugreen.axon");
        fs::write(install.join(".axon-install-complete"), version).unwrap();
        let info = install.join("Axon.app/Contents/Info.plist");
        let text = fs::read_to_string(&info).unwrap();
        let version =
            format!("<key>CFBundleShortVersionString</key><string>{version}</string></dict>");
        fs::write(&info, text.replace("</dict>", &version)).unwrap();
        cli
    });
    let status = |running: &str, answers: bool| {
        let health = json!({"jsonrpc": "2.0", "id": "health", "result": {
            "version": running, "platform": "macos", "ready": true, "processId": 77,
            "endpoint": "/tmp/x", "session": {"interactive": true, "graphical": true},
            "permissions": [], "capabilities": [],
        }});
        let _ = fs::remove_file(root.path().join("d.sock"));
        let daemon = answers.then(|| daemon(root.path(), &format!("{health}\n")));
        // The old command line, because nothing on this Mac points at the new one yet.
        let output = axon(&old, root.path(), &["status"]).output().unwrap();
        daemon.map(|daemon| daemon.join().unwrap());
        text(&output.stdout)
    };
    let waiting = status("0.4.2", true);
    assert!(waiting.contains("Not yet running:  0.4.3 at "), "{waiting}");
    let command = format!("{} daemon install", new.canonicalize().unwrap().display());
    assert!(
        waiting.contains(&command)
            || waiting.contains(&format!("{} daemon install", new.display())),
        "{waiting}"
    );
    assert!(!waiting.contains("safe to remove"), "{waiting}");
    assert!(!status("0.4.3", true).contains("Not yet running"));
    assert!(!status("0.4.3", false).contains("Not yet running"));
}

/// The real program against a feed named by `AXON_UPDATE_RELEASE_URL`.
#[test]
fn update_reads_the_named_feed_and_installs_nothing_it_should_not() {
    let root = temporary();
    let cli = fake_app(root.path(), "com.bleugreen.axon");
    let feed = |version: &str| {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/latest", listener.local_addr().unwrap());
        let body = json!({"tag_name": format!("v{version}"), "assets": []}).to_string();
        thread::spawn(move || {
            while let Ok((mut stream, _)) = listener.accept() {
                let reader = BufReader::new(stream.try_clone().unwrap());
                for line in reader.lines() {
                    if line.unwrap().is_empty() {
                        break;
                    }
                }
                let length = body.len();
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{body}"
                )
                .unwrap();
            }
        });
        url
    };
    let run = |url: &str, arguments: &[&str]| {
        let output = axon(&cli, root.path(), arguments)
            .env("AXON_UPDATE_RELEASE_URL", url)
            .output()
            .unwrap();
        let events: Vec<Value> = text(&output.stdout)
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        (output.status.code(), events)
    };
    let newer = feed("99.0.0");
    let (code, events) = run(&newer, &["update", "check", "--current", "0.5.0", "--json"]);
    assert_eq!(code, Some(0));
    assert_eq!(events[0]["event"], "checked");
    assert_eq!(events[0]["latestVersion"], "99.0.0");
    assert_eq!(events[0]["updateAvailable"], true);

    let install = ["update", "install", "--current", "0.5.0", "--json"];
    for (url, message) in [
        (&newer, "does not publish a macOS archive"),
        (&feed("0.5.0"), "is not newer than 0.5.0"),
        (&feed("0.4.9"), "is not newer than 0.5.0"),
    ] {
        let (code, events) = run(url, &install);
        assert_eq!(code, Some(1));
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["event"], "failed");
        let said = events[0]["message"].as_str().unwrap();
        assert!(said.contains(message), "{said}");
    }

    // While another one holds the lock, whoever started it.
    let held = fs::File::create(
        root.path()
            .join("Library/Application Support/Axon/update.lock"),
    )
    .unwrap();
    held.lock().unwrap();
    let (code, events) = run(&newer, &install);
    assert_eq!(code, Some(1));
    assert!(
        events[0]["message"]
            .as_str()
            .unwrap()
            .contains("already running")
    );
    drop(held);
    let (_, events) = run(&newer, &install);
    assert!(
        events[0]["message"]
            .as_str()
            .unwrap()
            .contains("macOS archive")
    );
}

/// Asserts that running `arguments` became `program`: same pid, arguments, environment, stdin and
/// exit status.
#[track_caller]
fn becomes(cli: &Path, root: &Path, arguments: &[&str], program: &Path) {
    let mut child = axon(cli, root, arguments)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let pid = child.id();
    child.stdin.take().unwrap().write_all(b"input\n").unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(
        text(&output.stdout),
        format!(
            "{}\n{pid}\n{}\n{}\ninput\n",
            program.canonicalize().unwrap().display(),
            arguments.join(" "),
            root.join("d.sock").display(),
        ),
        "{} {arguments:?}",
        cli.display()
    );
    assert_eq!(output.status.code(), Some(7));
}

/// Every way of reaching the CLI finds the bundle around it, which is what these refusals describe.
#[test]
fn lifecycle_verbs_find_their_bundle_through_any_link_and_refuse_one_they_cannot_use() {
    let root = temporary();
    let cli = fake_app(root.path(), "com.bleugreen.axon");
    for way in ways_to_run(root.path(), &cli) {
        for (arguments, code, message) in [
            (
                &["daemon"][..],
                2,
                "axon: daemon requires install, uninstall, or restart\n",
            ),
            (&["daemon", "install"], 1, "the menu executable"),
            (
                &["daemon", "restart"],
                1,
                "dev.axon.daemon is not registered",
            ),
            (&["start"], 1, "running from a temporary location"),
            (&["setup"], 1, "running from a temporary location"),
            (&[], 1, "running from a temporary location"),
        ] {
            let output = axon(&way, root.path(), arguments).output().unwrap();
            let stderr = text(&output.stderr);
            assert_eq!(output.status.code(), Some(code), "{arguments:?}: {stderr}");
            assert!(stderr.contains(message), "{arguments:?}: {stderr}");
            assert!(output.stdout.is_empty());
        }
    }
}

/// The bundle has no menu, so nothing may be registered from it, wherever it would go.
#[test]
fn an_incomplete_version_folder_is_refused_before_it_moves() {
    let root = temporary();
    let install = root.path().join(".local/lib/axon/0.5.1");
    let cli = fake_app(&install, "com.bleugreen.axon");
    fs::write(install.join(".axon-install-complete"), "0.5.1\n").unwrap();
    let output = axon(&cli, root.path(), &["daemon", "install"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(text(&output.stderr).contains("the menu executable"));
    assert!(!root.path().join("Applications").exists());
}

#[test]
fn mcp_becomes_the_daemons_facade_through_any_link() {
    let root = temporary();
    let cli = fake_app(root.path(), "com.bleugreen.axon");
    let main = root.path().join("Axon.app/Contents/MacOS/Axon");
    for way in ways_to_run(root.path(), &cli) {
        becomes(&way, root.path(), &["mcp", "--extra"], &main);
    }
}

#[test]
fn mcp_refuses_another_apps_bundle_and_no_bundle() {
    let root = temporary();
    let foreign = fake_app(root.path(), "com.example.other");
    let loose = root.path().join("axon");
    fs::copy(AXON, &loose).unwrap();
    for cli in [foreign, loose.clone()] {
        let output = axon(&cli, root.path(), &["mcp"]).output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
        assert!(text(&output.stderr).contains("not inside Axon.app"));
    }
    let output = axon(&loose, root.path(), &["daemon", "install"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(text(&output.stderr).contains("ships only inside Axon.app"));
}
