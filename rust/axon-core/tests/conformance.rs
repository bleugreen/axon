use axon_core::*;
use serde::Deserialize;
use serde_json::{Map, Value, json};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LookRequestControlsFixture {
    format: LookFormatControls,
    nonnegative: Vec<String>,
}

#[test]
fn a_locator_omits_absent_fields_and_round_trips() {
    let full = json!({
        "role": "AXButton",
        "subrole": "AXSubmitButton",
        "title": {"exact": "Submit"},
        "label": {"exact": "Submit order"},
        "value": {"contains": "Send"},
        "description": {"exact": "Send the order"},
        "identifier": {"exact": "submit"},
        "actions": ["AXPress"],
        "ancestors": [
            {"role": "AXGroup", "title": {"exact": "Checkout"}},
            {"role": "AXScrollArea"}
        ],
        "window": {"title": {"exact": "Order"}},
        "nearbyText": [{"contains": "Total"}],
        "frame": {"x": 640.0, "y": 420.0, "width": 96.0, "height": 32.0}
    });
    for wire in [full, json!({"role": "AXButton"})] {
        let locator: Locator = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(serde_json::to_value(locator).unwrap(), wire);
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LookFormatControls {
    accepted_values: Vec<String>,
}

#[test]
fn look_request_controls_match_shared_schema_fixture() {
    let fixture: LookRequestControlsFixture = serde_json::from_str(include_str!(
        "../../../schema/fixtures/look-request-controls.json"
    ))
    .unwrap();
    let look = backend_tools(ToolBackend::Linux)
        .unwrap()
        .into_iter()
        .find(|tool| tool["name"] == "look")
        .unwrap();
    let properties = &look["inputSchema"]["properties"];

    assert_eq!(
        properties["format"]["enum"],
        json!(fixture.format.accepted_values)
    );
    for name in fixture.nonnegative {
        assert_eq!(properties[&name]["minimum"], 0, "{name}");
        assert!(
            validate_tool_arguments(ToolBackend::Linux, "look", json!({name.clone(): -1})).is_err(),
            "{name}"
        );
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LocatorFixture {
    snapshot: Snapshot,
    cases: Vec<LocatorCase>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AmbiguousDiffFixture {
    baseline: Vec<AmbiguousDiffName>,
    fresh: Vec<AmbiguousDiffName>,
    expected_matched: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AmbiguousDiffName {
    name: String,
    candidate_label: String,
    identity_key: String,
}

#[test]
fn ambiguous_duplicate_order_never_authorizes_identity_pairing() {
    let fixture: AmbiguousDiffFixture = serde_json::from_str(include_str!(
        "../../../schema/fixtures/semantic-diff-ambiguous.json"
    ))
    .unwrap();
    let matched = fixture
        .fresh
        .iter()
        .filter(|fresh| {
            fixture.baseline.iter().any(|baseline| {
                baseline.name == fresh.name
                    && baseline.candidate_label == fresh.candidate_label
                    && baseline.identity_key == fresh.identity_key
            })
        })
        .map(|name| name.candidate_label.clone())
        .collect::<Vec<_>>();
    assert_eq!(matched, fixture.expected_matched);
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LookSinceWireFixture {
    unchanged: String,
    diff: String,
    baseline_expired: String,
    threshold: String,
}

#[test]
fn look_since_response_forms_are_byte_exact() {
    let fixture: LookSinceWireFixture = serde_json::from_str(include_str!(
        "../../../schema/fixtures/look-since-responses.json"
    ))
    .unwrap();
    let observation = Snapshot {
        id: SnapshotId("fixture-1".into()),
        app: Application {
            process_id: None,
            name: "Fixture".into(),
            identifier: Some("fixture.app".into()),
            menu_bars: Vec::new(),
            windows: vec![],
        },
    };
    let token = SinceToken::new("fixture.app", &observation.id, 7);
    let diff = SemanticDiff {
        added: vec![],
        removed: vec![],
        changed: vec![FieldChange {
            name: "field/search".into(),
            field: "value".into(),
            from: Value::Null,
            to: json!("axon"),
        }],
    };
    let responses = [
        (
            LookSinceResult::unchanged("Fixture", token.clone()),
            fixture.unchanged,
        ),
        (
            LookSinceResult::diff("Fixture", token.clone(), diff),
            fixture.diff,
        ),
        (
            LookSinceResult::fallback(
                "Fixture",
                observation.clone(),
                token.clone(),
                LookFallbackNote::BaselineExpired,
            ),
            fixture.baseline_expired,
        ),
        (
            LookSinceResult::fallback(
                "Fixture",
                observation,
                token,
                LookFallbackNote::DiffExceededThreshold,
            ),
            fixture.threshold,
        ),
    ];
    for (response, expected) in responses {
        assert_eq!(serde_json::to_string(&response).unwrap(), expected);
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LookObservationNotesFixture {
    no_windows: String,
    cases: Vec<LookObservationNoteCase>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LookObservationNoteCase {
    name: String,
    window_count: usize,
    note: Option<String>,
}

#[test]
fn full_app_observations_state_the_shared_no_windows_note() {
    let fixture: LookObservationNotesFixture = serde_json::from_str(include_str!(
        "../../../schema/fixtures/look-observation-notes.json"
    ))
    .unwrap();
    assert_eq!(fixture.no_windows, OBSERVATION_NOTE_NO_WINDOWS);

    for case in fixture.cases {
        let windows = (0..case.window_count)
            .map(|index| json!({"title": format!("Window {index}"), "root": {"role": "window"}}))
            .collect::<Vec<Value>>();
        let snapshot: Snapshot = serde_json::from_value(json!({
            "id": "fixture-1",
            "app": {"name": "Fixture", "identifier": "fixture.app", "windows": windows},
        }))
        .unwrap();

        // Both formats: an agent diagnosing with format:"debug" needs the same stated fact.
        for format in [LookFormat::Observation, LookFormat::Debug] {
            let rendered = format_snapshot(
                &snapshot,
                &LookDisplayOptions {
                    depth: None,
                    tree: true,
                    frames: false,
                    format,
                },
            );
            let observation = match format {
                LookFormat::Debug => &rendered["observation"],
                LookFormat::Observation => &rendered,
            };
            assert_eq!(
                observation.get("note").and_then(Value::as_str),
                case.note.as_deref(),
                "{} ({format:?})",
                case.name
            );
        }
    }
}

#[test]
fn wire_element_targets_are_strictly_app_scoped_semantic_names() {
    let target: WireElementTarget = serde_json::from_value(json!({
        "app": "Calculator",
        "name": "keypad/seven"
    }))
    .unwrap();
    assert_eq!(target.app, "Calculator");
    assert_eq!(target.name, "keypad/seven");
    assert!(target.validate().is_ok());

    assert!(serde_json::from_value::<WireElementTarget>(json!("s1:12")).is_err());
    assert!(
        serde_json::from_value::<WireElementTarget>(json!({
            "app": "Calculator",
            "locator": {"role": "Button", "title": "7"}
        }))
        .is_err()
    );
    assert!(
        serde_json::from_value::<WireElementTarget>(json!({
            "app": "Calculator",
            "name": "keypad/seven",
            "locator": {"role": "Button"}
        }))
        .is_err()
    );
    assert!(
        WireElementTarget {
            app: " ".into(),
            name: "seven".into()
        }
        .validate()
        .is_err()
    );
    assert!(
        WireElementTarget {
            app: "Calculator".into(),
            name: " ".into()
        }
        .validate()
        .is_err()
    );
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LocatorCase {
    name: String,
    locator: Locator,
    status: ResolutionStatus,
    confidence: Confidence,
    best_index: Option<usize>,
}

#[test]
fn locator_fixture_covers_filtering_scoring_and_explanations() {
    let fixture: LocatorFixture =
        serde_json::from_str(include_str!("../fixtures/locator-cases.json")).unwrap();
    for case in fixture.cases {
        let result = LocatorResolver::resolve(&case.locator, &fixture.snapshot);
        assert_eq!(result.status, case.status, "{} status", case.name);
        assert_eq!(
            result.confidence, case.confidence,
            "{} confidence",
            case.name
        );
        assert_eq!(
            result.best.as_ref().map(|c| c.index),
            case.best_index,
            "{} best",
            case.name
        );
        for candidate in result.candidates {
            assert!(!candidate.reasons.is_empty(), "{} explanation", case.name)
        }
    }
}

#[test]
fn handles_fail_across_snapshot_lifetimes() {
    let fixture: LocatorFixture =
        serde_json::from_str(include_str!("../fixtures/locator-cases.json")).unwrap();
    let handle = fixture.snapshot.handle(2);
    let mut newer = fixture.snapshot.clone();
    newer.id = SnapshotId("fixture-2".into());
    assert!(matches!(
        newer.index_for_handle(&handle),
        Err(HandleError::Stale { .. })
    ));
}

#[test]
fn rpc_envelopes_preserve_the_jsonrpc_wire_shape() {
    let response = JsonRpcResponse::success(JsonRpcId::Integer(7), json!({"success":true}));
    assert_eq!(
        serde_json::to_value(response).unwrap(),
        json!({"jsonrpc":"2.0","id":7,"result":{"success":true}})
    );
    assert!(
        serde_json::from_value::<JsonRpcResponse>(
            json!({"jsonrpc":"2.0","id":7,"result":{},"error":{"code":-1,"message":"bad"}})
        )
        .is_err()
    );
    assert!(
        serde_json::from_value::<JsonRpcResponse>(json!({"jsonrpc":"2.0","result":{}})).is_err()
    );
    assert!(
        serde_json::from_value::<JsonRpcResponse>(json!({"jsonrpc":"1.0","id":7,"result":{}}))
            .is_err()
    );
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SemanticFixture {
    snapshot: Snapshot,
    expected: Vec<ExpectedSemanticName>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExpectedSemanticName {
    source_index: usize,
    name: String,
    resolution: SemanticNameResolution,
    candidate_label: Option<String>,
}

#[test]
fn semantic_names_match_the_shared_language_neutral_fixture() {
    let fixture: SemanticFixture =
        serde_json::from_str(include_str!("../../../schema/fixtures/semantic-names.json")).unwrap();
    let actual = SemanticNameDeriver::derive(&fixture.snapshot);
    assert_eq!(actual.len(), fixture.expected.len());
    for expected in fixture.expected {
        let actual = actual
            .iter()
            .find(|name| name.source_index == expected.source_index)
            .unwrap();
        assert_eq!(actual.name, expected.name);
        assert_eq!(actual.resolution, expected.resolution);
        assert_eq!(actual.candidate_label, expected.candidate_label);
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LookScreenshotPolicyFixture {
    default_screenshot: bool,
    carve_outs: Map<String, Value>,
    explicit: Map<String, Value>,
    encoding: ScreenshotEncodingFixture,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ScreenshotEncodingFixture {
    max_dimension: u32,
    media_type: String,
    quality: String,
}

#[test]
fn shared_look_screenshot_policy_is_byte_exact() {
    let fixture: LookScreenshotPolicyFixture = serde_json::from_str(include_str!(
        "../../../schema/fixtures/look-screenshot-policy.json"
    ))
    .unwrap();

    assert!(fixture.default_screenshot);
    assert_eq!(fixture.carve_outs["appList"], false);
    assert_eq!(fixture.carve_outs["since"], false);
    assert_eq!(fixture.carve_outs["childPage"], false);
    assert_eq!(fixture.explicit["true"], true);
    assert_eq!(fixture.explicit["false"], false);
    assert_eq!(
        fixture.encoding.max_dimension,
        OBSERVATION_SCREENSHOT_MAX_DIMENSION
    );
    assert_eq!(
        fixture.encoding.media_type,
        OBSERVATION_SCREENSHOT_MEDIA_TYPE
    );
    assert_eq!(fixture.encoding.quality, OBSERVATION_SCREENSHOT_QUALITY);
}
