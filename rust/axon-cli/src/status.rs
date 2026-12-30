//! `status` and `doctor`: the health document as text or JSON.

use crate::Failure;
use axon_core::{HealthReport, JobState, exit_code, health::reason};
use std::path::PathBuf;

/// What is on disk beside the running daemon, for platforms that keep several installs.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Installs {
    /// A newer install that the running daemon was not started from.
    pub waiting: Option<Waiting>,
    /// Installs nothing points at.
    pub orphans: Vec<PathBuf>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Waiting {
    pub version: String,
    pub path: PathBuf,
    /// The command that starts it.
    pub start: String,
}

/// `status [--json]`. Describing a degraded machine is a success.
///
/// Only the text form shows `installs`.
pub fn run(
    arguments: &[String],
    current: impl FnOnce() -> HealthReport,
    installs: impl FnOnce(&HealthReport) -> Installs,
) -> Result<String, Failure> {
    if let Some(unexpected) = arguments.iter().find(|argument| *argument != "--json") {
        return Err(Failure::usage(format!(
            "unexpected status argument: {unexpected}"
        )));
    }
    let report = current();
    if arguments.is_empty() {
        Ok(text(&report, &installs(&report)))
    } else {
        // Through a `Value`, whose keys are sorted, so the document reads the same from any build.
        Ok(serde_json::to_value(&report)
            .expect("a health report serializes")
            .to_string())
    }
}

/// `doctor`: the running daemon's grants, and whether it holds `required`. The daemon is asked
/// because it is the process macOS grants them to.
pub fn doctor(report: &HealthReport, required: &str) -> (String, i32) {
    if !report.daemon.running {
        return (
            format!(
                "Daemon: not running ({})",
                or_unknown(&report.daemon.reason)
            ),
            exit_code::FAILURE,
        );
    }
    let lines: Vec<String> = report
        .permissions
        .iter()
        .map(|permission| format!("{}: {}", permission.name, granted(permission.granted)))
        .collect();
    let usable = report
        .permissions
        .iter()
        .any(|permission| permission.name == required && permission.granted);
    let code = if usable {
        exit_code::SUCCESS
    } else {
        exit_code::FAILURE
    };
    (lines.join("\n"), code)
}

fn text(report: &HealthReport, Installs { waiting, orphans }: &Installs) -> String {
    let mut lines = Vec::new();
    let mut line = |label: &str, value: String| lines.push(format!("{label:<18}{value}"));

    line("Version:", report.version.clone());
    if let Some(waiting) = waiting {
        line(
            "Not yet running:",
            format!("{} at {}", waiting.version, waiting.path.display()),
        );
        line("", format!("to switch to it, run: {}", waiting.start));
    }
    line(
        "Daemon:",
        match (report.daemon.running, report.daemon.ready) {
            (true, true) => "ready".into(),
            (true, false) => format!("running, not ready ({})", or_unknown(&report.daemon.reason)),
            _ => format!("not running ({})", or_unknown(&report.daemon.reason)),
        },
    );
    line("Endpoint:", report.daemon.endpoint.clone());
    let registration = &report.registration;
    let jobs = registration.jobs.as_deref().unwrap_or_default();
    line(
        "Registration:",
        match (&registration.path, jobs.first()) {
            _ if !registration.registered => "not registered".into(),
            // The job's label beside its path, because `launchctl` takes the label and nothing else
            // the product shows names it.
            (Some(path), Some(daemon)) => format!("{} -> {path}", daemon.label),
            (Some(path), None) => path.clone(),
            (None, _) => "registered".into(),
        },
    );
    for job in jobs {
        line(&format!("{}:", job.label), job_text(job));
    }
    let session = &report.session;
    line(
        "Session:",
        match (session.interactive, session.graphical, &session.reason) {
            (_, true, None) => "graphical".into(),
            // A desktop can be up and still degraded, as when accessibility is switched off.
            (_, true, Some(reason)) => format!("graphical, degraded ({reason})"),
            (true, false, reason) => format!("interactive, no desktop ({})", or_unknown(reason)),
            (false, false, reason) => format!("not interactive ({})", or_unknown(reason)),
        },
    );
    for permission in &report.permissions {
        line(
            &format!("{}:", permission.name),
            granted(permission.granted).into(),
        );
    }
    let unusable: Vec<&str> = report
        .capabilities
        .iter()
        .filter(|state| !state.usable)
        .map(|state| state.capability.as_str())
        .collect();
    line(
        "Unusable:",
        if unusable.is_empty() {
            "none".into()
        } else {
            unusable.join(", ")
        },
    );
    // An install nothing points at stays invisible until a client launches its stale CLI.
    if !orphans.is_empty() {
        let plural = if orphans.len() == 1 { "" } else { "s" };
        line(
            "Orphaned:",
            format!("{} install{plural} nothing points at", orphans.len()),
        );
        for orphan in orphans {
            line("", format!("{} (safe to remove)", orphan.display()));
        }
    }
    lines.join("\n")
}

fn job_text(job: &JobState) -> String {
    let state = match (job.loaded, job.process_id, &job.path) {
        (true, Some(process_id), _) => format!("loaded, running (pid {process_id})"),
        (true, None, _) => "loaded, not running".into(),
        (false, _, None) => "not registered".into(),
        (false, _, Some(_)) => "registered, not loaded".into(),
    };
    match &job.path {
        Some(path) => format!("{state} -> {path}"),
        None => state,
    }
}

fn granted(granted: bool) -> &'static str {
    if granted { "granted" } else { "not granted" }
}

fn or_unknown(code: &Option<String>) -> &str {
    code.as_deref().unwrap_or(reason::UNKNOWN)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn fixture(name: &str) -> HealthReport {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../schema/fixtures/health")
            .join(name);
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    fn shown(report: &HealthReport) -> String {
        run(&[], || report.clone(), |_| Installs::default()).unwrap()
    }

    #[test]
    fn json_is_one_line_with_sorted_keys_and_plain_slashes() {
        let report = fixture("macos-healthy.json");
        let line = run(&["--json".into()], || report.clone(), |_| unreachable!()).unwrap();
        assert!(!line.contains('\n'));
        assert!(line.starts_with(r#"{"capabilities":"#), "{line}");
        assert!(line.contains(r#""endpoint":"/"#), "{line}");
        assert_eq!(
            serde_json::from_str::<Value>(&line).unwrap(),
            serde_json::to_value(&report).unwrap()
        );
    }

    #[test]
    fn any_other_argument_is_a_usage_error() {
        assert_eq!(
            run(
                &["--json".into(), "--yaml".into()],
                || unreachable!(),
                |_| Installs::default()
            ),
            Err(Failure::usage("unexpected status argument: --yaml"))
        );
    }

    #[test]
    fn text_describes_each_macos_job() {
        let mut report = fixture("macos-healthy.json");
        report.registration.path = Some("/A.app/Contents/MacOS/Axon".into());
        report.registration.jobs = Some(vec![
            JobState {
                label: "dev.axon.daemon".into(),
                loaded: true,
                process_id: Some(77),
                path: Some("/A.app/Contents/MacOS/Axon".into()),
            },
            JobState {
                label: "dev.axon.menu".into(),
                loaded: false,
                process_id: None,
                path: None,
            },
        ]);
        let text = shown(&report);
        for expected in [
            "Daemon:           ready",
            "Registration:     dev.axon.daemon -> /A.app/Contents/MacOS/Axon",
            "dev.axon.daemon:  loaded, running (pid 77) -> /A.app/Contents/MacOS/Axon",
            "dev.axon.menu:    not registered",
            "Session:          graphical",
            "accessibility:    granted",
            "Unusable:         observeChanges",
        ] {
            assert!(
                text.lines().any(|line| line == expected),
                "{expected:?} not in\n{text}"
            );
        }
    }

    #[test]
    fn text_names_the_reason_for_every_degraded_state() {
        let mut report = fixture("macos-daemon-not-running.json");
        assert!(shown(&report).contains("not running (daemon-not-running)"));

        report.daemon.running = true;
        report.daemon.reason = Some(reason::VERSION_SKEW.into());
        assert!(shown(&report).contains("running, not ready (version-skew)"));

        report.session.graphical = false;
        report.session.interactive = true;
        report.session.reason = None;
        assert!(shown(&report).contains("interactive, no desktop (unknown)"));
        report.session.graphical = true;
        report.session.reason = Some(reason::ACCESSIBILITY_DISABLED.into());
        assert!(shown(&report).contains("graphical, degraded (accessibility-disabled)"));
    }

    #[test]
    fn text_names_an_install_that_is_not_running_yet() {
        let installs = |_: &HealthReport| Installs {
            waiting: Some(Waiting {
                version: "9.9.9".into(),
                path: "/A.app".into(),
                start: "/A.app/axon daemon install".into(),
            }),
            orphans: vec![],
        };
        let text = run(&[], || fixture("macos-healthy.json"), installs).unwrap();
        assert!(
            text.contains("\nNot yet running:  9.9.9 at /A.app\n                  to switch to it, run: /A.app/axon daemon install\n"),
            "{text}"
        );
    }

    #[test]
    fn text_lists_installs_nothing_points_at() {
        let report = fixture("macos-healthy.json");
        let installs = |_: &HealthReport| Installs {
            waiting: None,
            orphans: vec!["/lib/axon/0.3.4".into()],
        };
        let text = run(&[], || report, installs).unwrap();
        assert!(
            text.ends_with("Orphaned:         1 install nothing points at\n                  /lib/axon/0.3.4 (safe to remove)"),
            "{text}"
        );
    }

    #[test]
    fn doctor_succeeds_only_for_a_running_daemon_with_the_grant() {
        let healthy = doctor(&fixture("macos-healthy.json"), "accessibility");
        assert_eq!(
            healthy,
            (
                "accessibility: granted\nscreenRecording: granted".into(),
                exit_code::SUCCESS
            )
        );
        let denied = doctor(&fixture("macos-accessibility-denied.json"), "accessibility");
        assert!(denied.0.starts_with("accessibility: not granted"));
        assert_eq!(denied.1, exit_code::FAILURE);
        assert_eq!(
            doctor(&fixture("macos-daemon-not-running.json"), "accessibility"),
            (
                "Daemon: not running (daemon-not-running)".into(),
                exit_code::FAILURE
            )
        );
    }
}
