//! Conformance between the daemon's shell-v2 types and `schema/fixtures/shell`.
//!
//! The macOS menu shell is Swift and the daemon is Rust, and they meet only on the socket.
//! `Tests/AxonClientTests/ShellContractConformanceTests.swift` decodes these same files into the
//! shell's models, so both languages agreeing on these bytes is what makes shell-v2 one contract.
//! Each fixture is produced here by the code path the daemon actually answers with, not written
//! by hand.
//!
//! The macOS-only shapes (the Accessibility refusal and the consent service's answers) are pinned
//! by tests in `axon-mac`, which owns the code that produces them.
//!
//! After a deliberate contract change, `AXON_BLESS_SHELL_FIXTURES=1 cargo test -p axon-core --test
//! shell_contract` rewrites the files; the Swift conformance test then says whether the shell
//! still reads them.

use axon_core::{
    AccessibilityTrust, AutomationAuthorization, AutomationLeg, AutomationRequestReport,
    AutomationStatusReport, BrowserConsentState, Capability, CapabilityInfo, CapabilityState,
    ConsentNeed, ConsentOutcome, DaemonProvenance, DaemonReport, HealthPlatform, JsonRpcError,
    PermissionState, PermitResult, SHELL_CONTRACT_VERSION, SessionHealth, consent_in_progress,
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::{fs, path::PathBuf};

fn fixture_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../schema/fixtures/shell")
        .join(name)
}

fn fixture(name: &str) -> Value {
    let body =
        fs::read_to_string(fixture_path(name)).unwrap_or_else(|error| panic!("{name}: {error}"));
    serde_json::from_str(&body).unwrap_or_else(|error| panic!("{name}: {error}"))
}

/// Requires `produced` to serialize to exactly the fixture, and the fixture to decode back into the
/// same value. An exact match, not a subset: a field one side drops is a contract the other side
/// was never told about.
fn pin<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(name: &str, produced: &T) {
    let encoded = serde_json::to_value(produced).unwrap();
    if std::env::var_os("AXON_BLESS_SHELL_FIXTURES").is_some() {
        let mut body = serde_json::to_string_pretty(&encoded).unwrap();
        body.push('\n');
        fs::create_dir_all(fixture_path(name).parent().unwrap()).unwrap();
        fs::write(fixture_path(name), body).unwrap();
    }
    assert_eq!(
        encoded,
        fixture(name),
        "{name} does not match what the daemon answers"
    );
    let decoded: T = serde_json::from_value(fixture(name)).unwrap();
    assert_eq!(
        &decoded, produced,
        "{name} does not decode to what was produced"
    );
}

#[test]
fn daemon_report_carries_the_shell_contract_version() {
    let reported = Capability::ALL
        .iter()
        .map(|capability| CapabilityInfo {
            capability: *capability,
            usable: true,
            restriction: None,
        })
        .collect::<Vec<_>>();
    let report = DaemonReport {
        version: "0.4.0".into(),
        platform: HealthPlatform::Macos,
        ready: true,
        process_id: 4242,
        endpoint: "/tmp/axon.sock".into(),
        provenance: Some(DaemonProvenance {
            backend: "rust-axon-mac".into(),
            process_id: 4242,
            executable_path: "/Applications/Axon.app/Contents/MacOS/Axon".into(),
            version: "0.4.0".into(),
        }),
        shell_contract: Some(SHELL_CONTRACT_VERSION),
        session: SessionHealth::usable(None),
        permissions: vec![
            PermissionState::granted("accessibility"),
            PermissionState::granted("screenRecording"),
        ],
        capabilities: CapabilityState::complete(&reported),
    };
    pin("daemon-report.json", &report);
    assert_eq!(fixture("daemon-report.json")["shellContract"], 2);
}

#[test]
fn permit_reports_trust_after_prompting() {
    pin(
        "permit.json",
        &PermitResult {
            accessibility: AccessibilityTrust::Trusted,
            prompted: true,
        },
    );
}

#[test]
fn automation_shapes_round_trip() {
    pin(
        "automation-status.json",
        &AutomationStatusReport {
            need: ConsentNeed::Request,
            browsers: vec![
                BrowserConsentState {
                    app: "Safari".into(),
                    bundle_identifier: "com.apple.Safari".into(),
                    running: true,
                    status: Some(AutomationAuthorization::NotDetermined),
                    leg: Some(AutomationLeg::Checked),
                    detail: None,
                },
                BrowserConsentState {
                    app: "Google Chrome".into(),
                    bundle_identifier: "com.google.Chrome".into(),
                    running: false,
                    status: None,
                    leg: None,
                    detail: None,
                },
            ],
        },
    );
    pin(
        "automation-request.json",
        &AutomationRequestReport {
            need: ConsentNeed::None,
            outcomes: vec![ConsentOutcome {
                app: "Safari".into(),
                bundle_identifier: "com.apple.Safari".into(),
                granted: true,
                detail: None,
            }],
        },
    );
    pin(
        "automation-request-no-browser.json",
        &AutomationRequestReport {
            need: ConsentNeed::None,
            outcomes: vec![],
        },
    );
    let in_progress: JsonRpcError = consent_in_progress();
    pin("error-consent-in-progress.json", &in_progress);
    assert_eq!(in_progress.code, -32005);
}
