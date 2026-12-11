use axon_core::*;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::fs;
use std::path::PathBuf;

fn rust_fixture_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures")
        .join(name)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LookRequestControlsFixture {
    format: LookFormatControls,
    nonnegative: Vec<String>,
}

/// The locator shape a Rust recording writes: identity, plus the scope that disambiguated it.
///
/// A persisted locator never carries `value`, `frame`, `actions`, or `nearbyText` — see
/// [`axon_core::persisted_locator`] — so a fixture that pins what this producer emits must not
/// either. Window scope is a bare title because that is all the shared pipeline records.
fn recorder_locator() -> Locator {
    Locator {
        role: Some("AXButton".into()),
        subrole: None,
        title: Some(TextMatcher::Exact {
            value: "Submit".into(),
            case_sensitive: false,
        }),
        label: None,
        value: None,
        description: Some(TextMatcher::Exact {
            value: "Send the order".into(),
            case_sensitive: false,
        }),
        identifier: Some(TextMatcher::Exact {
            value: "submit".into(),
            case_sensitive: false,
        }),
        actions: Vec::new(),
        ancestors: vec![
            AncestorLocator {
                role: Some("AXGroup".into()),
                title: Some(TextMatcher::Exact {
                    value: "Checkout".into(),
                    case_sensitive: false,
                }),
                ..AncestorLocator::default()
            },
            AncestorLocator {
                role: Some("AXScrollArea".into()),
                ..AncestorLocator::default()
            },
        ],
        window: Some(AncestorLocator {
            title: Some(TextMatcher::Exact {
                value: "Order".into(),
                case_sensitive: false,
            }),
            ..AncestorLocator::default()
        }),
        nearby_text: Vec::new(),
        frame: None,
    }
}

/// Every locator field populated, including the scoring hints a persisted artifact drops. Rust
/// still parses and re-emits documents authored elsewhere, so the codec owes them a round trip.
fn full_shape_locator() -> Locator {
    Locator {
        value: Some(TextMatcher::Contains {
            value: "Send".into(),
            case_sensitive: false,
        }),
        label: Some(TextMatcher::Exact {
            value: "Submit order".into(),
            case_sensitive: false,
        }),
        subrole: Some("AXSubmitButton".into()),
        actions: vec!["AXPress".into()],
        nearby_text: vec![TextMatcher::Contains {
            value: "Total".into(),
            case_sensitive: false,
        }],
        frame: Some(Rect {
            x: 640.0,
            y: 420.0,
            width: 96.0,
            height: 32.0,
        }),
        ..recorder_locator()
    }
}

fn rust_recording_fixture() -> AxnDocument {
    let semantic = json!({
        "app": "com.example.Parity",
        "name": "query-field",
        "locator": {"role": "AXTextField", "identifier": "query", "title": "Query"}
    });
    let submit = json!({
        "app": "com.example.Parity",
        "name": "submit-button",
        "locator": recorder_locator()
    });
    let groups = vec![
        RecordedUserEventGroup::new(RecordedUserAction::SetValue {
            target: semantic.clone(),
            value: "grouped text".into(),
            fact_target: Some(semantic),
        }),
        RecordedUserEventGroup::new(RecordedUserAction::Click { target: submit })
            .with_observed(vec![json!({"notification": "AXWindowCreated"})]),
        RecordedUserEventGroup::new(RecordedUserAction::Click {
            target: json!({"app": "com.example.Parity", "point": {"x": 42.0, "y": 84.0}}),
        })
        .with_warnings(vec![
            "could not derive a canonical semantic target; recorded point fallback".into(),
        ]),
        RecordedUserEventGroup::new(RecordedUserAction::SetValue {
            target: json!({
                "app": "com.example.Parity",
                "name": "secret-field",
                "locator": {"role": "AXSecureTextField", "identifier": "secret"}
            }),
            value: "<redacted: active-credential>".into(),
            fact_target: None,
        })
        .with_warnings(vec![
            "credential value was redacted before recording".into(),
        ]),
        RecordedUserEventGroup::new(RecordedUserAction::Scroll {
            target: None,
            app: Some("com.example.Parity".into()),
            delta_x: 0.0,
            delta_y: -30.0,
        }),
        RecordedUserEventGroup::new(RecordedUserAction::Scroll {
            target: None,
            app: Some("com.example.Parity".into()),
            delta_x: 0.0,
            delta_y: 20.0,
        }),
    ];
    UserRecordingTranslator::new()
        .axn_document(&groups, Vec::new(), &RedactionMarkerTaint)
        .unwrap()
}

#[test]
fn recorder_shaped_locator_omits_absent_fields_and_round_trips() {
    let locator = full_shape_locator();
    let document = AxnDocument {
        version: 2,
        arguments: vec![AxnArgument {
            name: "recipient".into(),
            kind: ArgumentType::String,
            description: None,
            default: None,
            source: None,
            unknown_fields: Map::new(),
        }],
        actions: vec![AxnAction {
            id: Some("a001".into()),
            tool: "click".into(),
            requires: Vec::new(),
            expects: Vec::new(),
            params: Map::from_iter([(
                "target".into(),
                json!({
                    "app": "com.example.Parity",
                    "name": "submit-button",
                    "locator": locator,
                }),
            )]),
        }],
        flags: Map::new(),
    };

    let yaml = AxnCodec::to_yaml(&document).unwrap();
    assert!(!yaml.contains(": null"), "unexpected null field in {yaml}");
    assert_eq!(AxnCodec::parse(&yaml).unwrap(), document);

    let json = AxnCodec::to_json(&document).unwrap();
    assert!(!json.contains(": null"), "unexpected null field in {json}");
    assert_eq!(AxnCodec::parse(&json).unwrap(), document);
}

#[test]
fn rust_recording_v2_output_matches_producer_owned_fixtures() {
    let document = rust_recording_fixture();
    let yaml = AxnCodec::to_yaml(&document).unwrap();
    let json = format!("{}\n", AxnCodec::to_json(&document).unwrap());
    if std::env::var_os("UPDATE_RUST_EXPORT_FIXTURES").is_some() {
        fs::write(rust_fixture_path("rust-user-recording-v2.yaml"), &yaml).unwrap();
        fs::write(rust_fixture_path("rust-user-recording-v2.json"), &json).unwrap();
    }
    assert_eq!(
        yaml,
        include_str!("../fixtures/rust-user-recording-v2.yaml")
    );
    assert_eq!(
        json,
        include_str!("../fixtures/rust-user-recording-v2.json")
    );

    assert_eq!(document.actions.len(), 5);
    assert_eq!(document.actions[0].expects[0].id, "a001.value.0");
    assert_eq!(document.actions[1].requires, ["a001.value.0"]);
    assert_eq!(document.actions[1].expects[0].id, "a002.changed.0");
    assert_eq!(
        document.actions[2].params["target"]["point"],
        json!({"x":42.0,"y":84.0})
    );
    assert_eq!(
        document.actions[3].params["value"],
        "<redacted: active-credential>"
    );
    assert_eq!(document.actions[4].params["deltaY"], -120.0);

    // What a recording persists is identity and scope. State belongs to the capture, not to the
    // artifact that outlives it.
    let mut locators = Vec::new();
    collect_locators(&serde_json::to_value(&document).unwrap(), &mut locators);
    assert_eq!(locators.len(), 4, "every semantic target carries a locator");
    for locator in locators {
        for state in ["value", "frame", "actions", "nearbyText"] {
            assert!(
                locator.get(state).is_none(),
                "{state} in a recorded locator: {locator}"
            );
        }
    }
}

fn collect_locators(value: &Value, out: &mut Vec<Value>) {
    match value {
        Value::Object(object) => {
            if let Some(locator) = object.get("locator") {
                out.push(locator.clone());
            }
            for nested in object.values() {
                collect_locators(nested, out);
            }
        }
        Value::Array(items) => items.iter().for_each(|item| collect_locators(item, out)),
        _ => {}
    }
}

#[test]
fn rust_history_v2_output_matches_producer_owned_fixture_and_range_counts() {
    let store = ActionHistoryStore::default();
    let redaction =
        ObservationRedactionContext::from_active_secrets(["fixture-history-secret".into()]);
    for (id, method, params) in [
        (1, "look", json!({"app":"Parity"})),
        (
            2,
            "click",
            json!({"target":{"app":"Parity","point":{"x":10,"y":20}},"note":"fixture-history-secret"}),
        ),
        (3, "keyboard", json!({"app":"Parity","text":"done"})),
    ] {
        store.record_redacted(
            &JsonRpcRequest::new(Some(JsonRpcId::Integer(id)), method, Some(params)),
            &JsonRpcResponse::success(JsonRpcId::Integer(id), json!({"action":{"success":true}})),
            "rust-fixture",
            None,
            &redaction,
        );
    }
    let export = store
        .export_script("rust-fixture", true, Some("c1"), Some("c2"), None)
        .unwrap();
    if std::env::var_os("UPDATE_RUST_EXPORT_FIXTURES").is_some() {
        fs::write(
            rust_fixture_path("rust-action-history-v2.yaml"),
            &export.script,
        )
        .unwrap();
    }
    assert_eq!(
        export.script,
        include_str!("../fixtures/rust-action-history-v2.yaml")
    );
    assert_eq!(export.record_count, 2);
    assert_eq!(export.action_count, 2);
    assert!(export.script.contains("<redacted: active-credential>"));
    assert!(!export.script.contains("fixture-history-secret"));
}

/// A window holding one editable text area, with whatever the user had typed into it so far.
fn document_capture(id: &str, text: &str) -> Snapshot {
    Snapshot {
        id: SnapshotId(id.into()),
        app: Application {
            name: "Editor".into(),
            process_id: Some(4242),
            identifier: Some("com.example.editor".into()),
            menu_bars: Vec::new(),
            windows: vec![Window {
                title: Some("Untitled".into()),
                root: serde_json::from_value(json!({
                    "role": "AXWindow",
                    "title": "Untitled",
                    "children": [{
                        "role": "AXTextArea",
                        "identifier": "document",
                        "value": text,
                        "editable": true
                    }]
                }))
                .unwrap(),
            }],
        },
    }
}

/// The bench acceptance behind the persisted-locator rule: a saved `type` step replayed against
/// the interface it was saved from must not report drift. Pinning the element's value made that
/// impossible, because the typing the step performs is itself the change the locator would see.
#[test]
fn a_saved_type_step_replayed_against_its_own_effect_reports_no_drift() {
    let capture = document_capture("capture", "before");
    let mut registry = SemanticNameRegistry::default();
    let name = registry
        .register(&capture, axon_core::SemanticRegistrationCoverage::Complete)
        .into_iter()
        .find(|name| name.role == "AXTextArea")
        .unwrap()
        .name;
    let saved = registry
        .durable_locator("com.example.editor", &name)
        .expect("the saved action carries a durable locator");
    let saved: Locator = serde_json::from_value(Value::Object(saved)).unwrap();

    // Replay: the same interface, after the step being replayed has typed into it.
    let live = document_capture("live", "before and what replay typed");
    let resolution = LocatorResolver::resolve(&saved, &live);
    let action = AxnAction {
        id: Some("a001".into()),
        tool: "type".into(),
        requires: Vec::new(),
        expects: Vec::new(),
        params: Map::from_iter([(
            "target".into(),
            json!({"app": "com.example.editor", "name": name, "locator": saved}),
        )]),
    };
    let canonical = canonical_target_resolution(&saved, &live, &resolution);

    assert_eq!(canonical.status, ResolutionStatus::Unique);
    assert_eq!(
        healing_event(&action, 0, &canonical, &[], |_, _| true).map(|event| event.diff),
        None,
        "a locator that claims only identity has nothing to drift"
    );

    // The shape this replaced: the same step with the capture's value pinned halts healing on
    // every replay, because the proposal can never verify against a document the step rewrote.
    let pinned = Locator {
        value: Some(TextMatcher::Exact {
            value: "before".into(),
            case_sensitive: false,
        }),
        ..saved
    };
    let pinned_resolution = LocatorResolver::resolve(&pinned, &live);
    let pinned_canonical = canonical_target_resolution(&pinned, &live, &pinned_resolution);
    let halted = healing_event(&action, 0, &pinned_canonical, &[], |_, _| false)
        .expect("a pinned value drifts as soon as the step runs");
    assert_eq!(halted.status, LocatorHealStatus::Halted);
}

#[test]
fn rust_producer_fixtures_parse_and_replay_through_rust() {
    for source in [
        include_str!("../fixtures/rust-user-recording-v2.yaml"),
        include_str!("../fixtures/rust-user-recording-v2.json"),
        include_str!("../fixtures/rust-action-history-v2.yaml"),
    ] {
        let document = AxnCodec::parse(source).unwrap();
        let mut dispatcher = NoDispatch;
        let result = AxnRunner::new(&mut dispatcher)
            .run(
                &document,
                &Map::new(),
                RunOptions {
                    dry_run: Some(true),
                    continue_on_error: Some(true),
                },
            )
            .unwrap();
        assert_eq!(result.trace.len(), document.actions.len());
    }
}

/// The axon-mac `look` of Calculator committed by the macOS acceptance harness: the capture a
/// Swift-made Calculator recording has to resolve against after the cutover.
fn axon_mac_calculator_capture() -> Snapshot {
    let response: Value = serde_json::from_str(include_str!(
        "../../../scripts/macos-toolkit-acceptance/live/responses/look-full.json"
    ))
    .unwrap();
    serde_json::from_value(response["response"]["result"]["structuredContent"].clone()).unwrap()
}

/// A recording the production Swift 0.3.6 daemon saved replays on axon-mac. Swift wrote each
/// key's AXDescription under the locator's `description`; axon-mac presents AXDescription as the
/// node's `label`, so this resolves only because a `description` with no `label` beside it is
/// also satisfied by the element's label. Replaying the unchanged recording must not propose a
/// heal either: the evidence has to read the field the resolver matched.
#[test]
fn swift_0_3_6_calculator_recording_resolves_on_an_axon_mac_capture() {
    let document = AxnCodec::parse(include_str!(
        "../fixtures/swift-calculator-recording-0.3.6.axn"
    ))
    .unwrap();
    let capture = axon_mac_calculator_capture();
    let expected = ["One", "Add", "Two", "Equals"];
    assert_eq!(document.actions.len(), expected.len());

    let mut registry = SemanticNameRegistry::default();
    for (index, (action, identifier)) in document.actions.iter().zip(expected).enumerate() {
        let target = action.params["target"].as_object().unwrap();
        let locator: Locator = serde_json::from_value(target["locator"].clone()).unwrap();

        let resolution = LocatorResolver::resolve(&locator, &capture);
        assert_eq!(
            resolution.status,
            ResolutionStatus::Unique,
            "{identifier}: {} candidates in snapshot {}",
            resolution.candidates.len(),
            resolution.snapshot_id.0
        );
        let best = capture.node(resolution.best.unwrap().index).unwrap();
        assert_eq!(best.identifier.as_deref(), Some(identifier));

        let wire = WireElementTarget {
            app: target["app"].as_str().unwrap().into(),
            name: target["name"].as_str().unwrap().into(),
        };
        registry.register_replay_locator(wire.clone(), locator);
        let SemanticSelection::Selected(context) = registry.select(&wire) else {
            panic!("{identifier}: the replay locator was not selected");
        };
        assert!(matches!(
            context.resolve(&capture),
            SemanticLookup::Unique { .. }
        ));
        let replayed = replay_target_resolution_for_context(&context, &capture).unwrap();
        assert_eq!(replayed.status, ResolutionStatus::Unique, "{identifier}");
        assert_eq!(
            healing_event(action, index, &replayed, &[], |_, _| true).map(|event| event.diff),
            None,
            "{identifier}: an unchanged Swift recording has nothing to heal"
        );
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

fn tied_fact_resolution() -> Resolution {
    let candidate = Candidate {
        index: 0,
        handle: SnapshotHandle("snapshot:test:0".into()),
        role: "AXButton".into(),
        title: Some("Same".into()),
        frame: None,
        score: 1_000,
        reasons: vec!["role".into()],
    };
    Resolution {
        status: ResolutionStatus::Ambiguous,
        snapshot_id: SnapshotId("snapshot:test".into()),
        confidence: Confidence::None,
        // Keep a tempting candidate here so this test protects the status boundary rather than
        // relying on the resolver's current choice to suppress `best` for a tie.
        best: Some(candidate.clone()),
        candidates: vec![
            candidate.clone(),
            Candidate {
                index: 1,
                handle: SnapshotHandle("snapshot:test:1".into()),
                ..candidate
            },
        ],
    }
}

#[test]
fn semantic_facts_reject_ambiguous_resolution_before_consuming_best() {
    for kind in ["exists", "focused", "enabled", "value", "selected"] {
        let fact: ExpectedFact = serde_json::from_value(json!({
            "id": format!("ambiguous.{kind}"),
            "kind": kind,
            "target": {"app":"Example", "locator":{"role":"AXButton"}}
        }))
        .unwrap();
        let error = unique_expected_fact_candidate(&fact, &tied_fact_resolution()).unwrap_err();
        assert!(error.contains("Ambiguous"), "{kind}: {error}");
    }
}

struct AmbiguousFactDispatcher {
    dispatched: usize,
}

impl ToolDispatcher for AmbiguousFactDispatcher {
    fn dispatch(&mut self, _tool: &str, _params: &Map<String, Value>) -> DispatchOutcome {
        self.dispatched += 1;
        DispatchOutcome {
            success: true,
            dispatched_without_semantic_verification: false,
            result: json!({"action":{"success":true}}),
            error: None,
            resolution: None,
        }
    }

    fn verify(&mut self, fact: &ExpectedFact) -> Result<(), String> {
        unique_expected_fact_candidate(fact, &tied_fact_resolution()).map(|_| ())
    }
}

#[test]
fn ambiguous_fact_is_not_established_for_a_later_requires_clause() {
    let fact = json!({
        "id":"first.exists.1", "kind":"exists",
        "target":{"app":"Example", "locator":{"role":"AXButton"}}
    });
    let doc = semantic_doc(json!([
        {"tool":"click", "target":{"app":"Example","name":"button","locator":{"role":"AXButton"}}, "expects":[fact]},
        {"tool":"click", "target":{"app":"Example","name":"button","locator":{"role":"AXButton"}}, "requires":["first.exists.1"]}
    ]));
    let mut dispatcher = AmbiguousFactDispatcher { dispatched: 0 };
    let result = AxnRunner::new(&mut dispatcher)
        .run(
            &doc,
            &Map::new(),
            RunOptions {
                dry_run: Some(false),
                continue_on_error: Some(true),
            },
        )
        .unwrap();

    assert!(!result.success);
    assert_eq!(
        dispatcher.dispatched, 1,
        "requires must fail before the later dispatch"
    );
    assert!(
        result.trace[0]
            .error
            .as_deref()
            .unwrap()
            .contains("Ambiguous")
    );
    let require_error = result.trace[1].error.as_deref().unwrap();
    assert!(
        require_error.contains("required fact is unavailable"),
        "{require_error}"
    );
}

#[test]
fn changed_polls_fresh_captures_until_a_delayed_transition() {
    let doc = semantic_doc(json!([{
        "tool":"click","target":{"app":"Example","name":"button","locator":{"role":"AXButton"}},
        "expects":[{"id":"click.changed.1","kind":"changed","target":{"app":"Example","locator":{"role":"AXWindow"}}}]
    }]));
    let mut dispatcher = SemanticDispatcher {
        states: vec![Map::new()],
        cursor: 0,
        dispatched: 0,
        fail_dispatch: false,
        changed_captures: vec![
            json!({"value":"before"}),
            json!({"value":"before"}),
            json!({"value":"after"}),
        ],
        changed_cursor: 0,
    };
    let result = AxnRunner::new(&mut dispatcher)
        .run(
            &doc,
            &Map::new(),
            RunOptions {
                dry_run: Some(false),
                continue_on_error: Some(false),
            },
        )
        .unwrap();
    assert!(result.success);
    assert_eq!(dispatcher.changed_cursor, 3);
}

#[test]
fn established_changed_fact_can_satisfy_a_later_requirement() {
    let doc = semantic_doc(json!([
        {"tool":"click","target":{"app":"Example","name":"first","locator":{"role":"AXButton"}},"expects":[{"id":"first.changed.1","kind":"changed","target":{"app":"Example","locator":{"role":"AXWindow"}}}]},
        {"tool":"click","target":{"app":"Example","name":"second","locator":{"role":"AXButton"}},"requires":["first.changed.1"]}
    ]));
    let mut dispatcher = SemanticDispatcher {
        states: vec![Map::new()],
        cursor: 0,
        dispatched: 0,
        fail_dispatch: false,
        changed_captures: vec![json!({"value":"before"}), json!({"value":"after"})],
        changed_cursor: 0,
    };
    let result = AxnRunner::new(&mut dispatcher)
        .run(
            &doc,
            &Map::new(),
            RunOptions {
                dry_run: Some(false),
                continue_on_error: Some(false),
            },
        )
        .unwrap();
    assert!(result.success);
    assert_eq!(dispatcher.dispatched, 2);
    assert_eq!(dispatcher.changed_cursor, 2);
}

#[test]
fn v2_replay_registers_locator_and_strips_recording_metadata() {
    let doc = AxnCodec::parse(include_str!("../fixtures/swift-action-history-v2.yaml")).unwrap();
    let mut dispatcher = Dispatcher {
        calls: vec![],
        fail_at: None,
        registrations: vec![],
    };
    AxnRunner::new(&mut dispatcher)
        .with_source("op", |_: &str| Ok(Some("secret".into())))
        .with_source("env", |_: &str| Ok(Some("/tmp/report".into())))
        .run(
            &doc,
            &serde_json::from_value(json!({"recipient":"test@example.com"})).unwrap(),
            RunOptions {
                dry_run: None,
                continue_on_error: None,
            },
        )
        .unwrap();
    assert_eq!(dispatcher.registrations.len(), 1);
    assert_eq!(dispatcher.registrations[0].0, "Example");
    assert_eq!(dispatcher.registrations[0].1, "submit-button");
    assert_eq!(
        dispatcher.calls[0].1["target"],
        json!({"app":"Example","name":"submit-button"})
    );
}

#[test]
fn v1_and_malformed_v2_targets_are_rejected_for_replay() {
    let v1 = AxnCodec::parse(include_str!("../fixtures/workflow.axn")).unwrap();
    let mut dispatcher = NoDispatch;
    let error = AxnRunner::new(&mut dispatcher)
        .run(
            &v1,
            &Map::new(),
            RunOptions {
                dry_run: None,
                continue_on_error: None,
            },
        )
        .unwrap_err()
        .to_string();
    assert!(error.contains("version 1 targets are obsolete"));
    let malformed = AxnCodec::parse(
        "version: 2\nactions:\n- tool: click\n  target: {app: Example, name: submit}\n",
    )
    .unwrap();
    let error = AxnRunner::new(&mut dispatcher)
        .run(
            &malformed,
            &Map::new(),
            RunOptions {
                dry_run: None,
                continue_on_error: None,
            },
        )
        .unwrap_err()
        .to_string();
    assert!(error.contains("attached locator"));
}

#[test]
fn parameter_validation_is_strict_before_dispatch() {
    let source = r#"{"version":2,"args":[{"name":"token","type":"secret","source":"env://TOKEN"}],"actions":[{"tool":"type","target":{"app":"Example","name":"field","locator":{}},"value":"{{ missing }}"}]}"#;
    let doc = AxnCodec::parse(source).unwrap();
    let mut dispatcher = Dispatcher {
        calls: vec![],
        fail_at: None,
        registrations: vec![],
    };
    let mut runner =
        AxnRunner::new(&mut dispatcher).with_source("env", |_: &str| Ok(Some("secret".into())));
    let error = runner
        .run(
            &doc,
            &Map::new(),
            RunOptions {
                dry_run: None,
                continue_on_error: None,
            },
        )
        .unwrap_err()
        .to_string();
    assert!(error.contains("undeclared arg reference: missing"));
    drop(runner);
    assert!(dispatcher.calls.is_empty());
}

fn replayable_workflow() -> AxnDocument {
    let mut doc = AxnCodec::parse(include_str!("../fixtures/workflow.axn")).unwrap();
    doc.version = 2;
    for action in &mut doc.actions {
        if action.params.contains_key("target") {
            action.params.insert("target".into(), json!({"app":"Example","name":"field","locator":{"role":"AXTextField"},"recording":{"ignored":true}}));
        }
    }
    doc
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

struct Dispatcher {
    calls: Vec<(String, Map<String, Value>)>,
    fail_at: Option<usize>,
    registrations: Vec<(String, String, Locator)>,
}
impl ToolDispatcher for Dispatcher {
    fn register_replay_target(
        &mut self,
        app: &str,
        name: &str,
        locator: &Locator,
    ) -> Result<(), String> {
        self.registrations
            .push((app.into(), name.into(), locator.clone()));
        Ok(())
    }
    fn dispatch(&mut self, tool: &str, params: &Map<String, Value>) -> DispatchOutcome {
        let index = self.calls.len();
        self.calls.push((tool.into(), params.clone()));
        if self.fail_at == Some(index) {
            DispatchOutcome {
                success: false,
                dispatched_without_semantic_verification: false,
                result: Value::Null,
                error: Some("boom".into()),
                resolution: None,
            }
        } else {
            DispatchOutcome {
                success: true,
                dispatched_without_semantic_verification: false,
                result: json!({"ok":true}),
                error: None,
                resolution: None,
            }
        }
    }
    fn verify(&mut self, _fact: &ExpectedFact) -> Result<(), String> {
        Ok(())
    }
}

#[test]
fn axn_round_trip_binding_and_trace_semantics() {
    let doc = replayable_workflow();
    let yaml = AxnCodec::to_yaml(&doc).unwrap();
    assert_eq!(AxnCodec::parse(&yaml).unwrap(), doc);
    let mut dispatcher = Dispatcher {
        calls: vec![],
        fail_at: Some(1),
        registrations: vec![],
    };
    let mut runner = AxnRunner::new(&mut dispatcher).with_source("env", |source: &str| {
        Ok((source == "env://TOKEN").then(|| "s3cr3t".into()))
    });
    let args = serde_json::from_value(json!({"recipient":"ada@example.com"})).unwrap();
    let result = runner
        .run(
            &doc,
            &args,
            RunOptions {
                dry_run: Some(false),
                continue_on_error: Some(false),
            },
        )
        .unwrap();
    assert!(!result.success);
    assert_eq!(result.trace.len(), 2);
    assert_eq!(result.trace[1].index, 1);
    assert_eq!(result.trace[1].tool, "click");
    assert_eq!(result.trace[1].error.as_deref(), Some("boom"));
}

#[test]
fn continue_on_error_preserves_trace_and_secret_is_redacted() {
    let doc = replayable_workflow();
    let mut dispatcher = Dispatcher {
        calls: vec![],
        fail_at: Some(1),
        registrations: vec![],
    };
    let mut runner =
        AxnRunner::new(&mut dispatcher).with_source("env", |_: &str| Ok(Some("s3cr3t".into())));
    let args = serde_json::from_value(json!({"recipient":"ada@example.com"})).unwrap();
    let result = runner
        .run(
            &doc,
            &args,
            RunOptions {
                dry_run: Some(false),
                continue_on_error: Some(true),
            },
        )
        .unwrap();
    assert_eq!(result.trace.len(), 3);
    assert_eq!(
        result.trace[2].result,
        Some(Value::String("<redacted: contains-secret>".into()))
    );
    drop(runner);
    assert_eq!(dispatcher.calls[2].1["value"], "Bearer s3cr3t");
}

#[test]
fn rpc_envelopes_preserve_jsonrpc_and_batch_wire_shape() {
    let response = JsonRpcResponse::success(
        JsonRpcId::Integer(7),
        serde_json::to_value(RunEnvelope {
            batch: json!({"success":true}),
        })
        .unwrap(),
    );
    assert_eq!(
        serde_json::to_value(response).unwrap(),
        json!({"jsonrpc":"2.0","id":7,"result":{"batch":{"success":true}}})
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

struct NoDispatch;
impl ToolDispatcher for NoDispatch {
    fn dispatch(&mut self, _tool: &str, _params: &Map<String, Value>) -> DispatchOutcome {
        panic!("dry run dispatched")
    }
    fn verify(&mut self, _fact: &ExpectedFact) -> Result<(), String> {
        panic!("dry run verified")
    }
}

#[test]
fn document_flags_drive_dry_run_without_backend_verification() {
    let mut doc = replayable_workflow();
    doc.flags.insert("dryRun".into(), Value::Bool(true));
    doc.flags
        .insert("continueOnError".into(), Value::Bool(true));
    let mut dispatcher = NoDispatch;
    let mut runner =
        AxnRunner::new(&mut dispatcher).with_source("env", |_: &str| Ok(Some("secret".into())));
    let args = serde_json::from_value(json!({"recipient":"ada@example.com"})).unwrap();
    let result = runner
        .run(
            &doc,
            &args,
            RunOptions {
                dry_run: None,
                continue_on_error: None,
            },
        )
        .unwrap();
    assert!(result.dry_run);
    assert!(result.continue_on_error);
    assert_eq!(result.trace.len(), 3);
    assert!(!result.success);
    assert_eq!(
        result.trace[1].error.as_deref(),
        Some("required fact is unavailable: email.value")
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

#[test]
fn swift_shaped_semantic_facts_cover_supported_state_vocabulary() {
    let cases = [
        (
            json!({"id":"exists","kind":"exists","target":{"app":"Example","locator":{"role":"AXButton"}}}),
            json!({"exists":true}),
        ),
        (
            json!({"id":"window","kind":"window","target":{"app":"Example","locator":{"role":"AXWindow"}}}),
            json!({"exists":true}),
        ),
        (
            json!({"id":"focused","kind":"focused","target":{"app":"Example","locator":{"role":"AXTextField"}},"state":{"focused":true}}),
            json!({"focused":true}),
        ),
        (
            json!({"id":"enabled","kind":"enabled","target":{"app":"Example","locator":{"role":"AXButton"}},"state":{"enabled":{"equals":false}}}),
            json!({"enabled":false}),
        ),
        (
            json!({"id":"value","kind":"value","target":{"app":"Example","locator":{"role":"AXTextField"}},"state":{"value":{"contains":"HELLO"}}}),
            json!({"value":"hello world"}),
        ),
        (
            json!({"id":"selected","kind":"selected","target":{"app":"Example","locator":{"role":"AXCheckBox"}},"state":{"selected":{"exact":"1","caseSensitive":true}}}),
            json!({"selected":"1"}),
        ),
    ];
    for (fact, observed) in cases {
        let fact: ExpectedFact = serde_json::from_value(fact).unwrap();
        verify_expected_fact_state(&fact, observed.as_object().unwrap()).unwrap();
    }
}

struct SemanticDispatcher {
    states: Vec<Map<String, Value>>,
    cursor: usize,
    dispatched: usize,
    fail_dispatch: bool,
    changed_captures: Vec<Value>,
    changed_cursor: usize,
}
impl ToolDispatcher for SemanticDispatcher {
    fn dispatch(&mut self, _tool: &str, _params: &Map<String, Value>) -> DispatchOutcome {
        self.dispatched += 1;
        DispatchOutcome {
            success: !self.fail_dispatch,
            dispatched_without_semantic_verification: self.fail_dispatch,
            result: json!({"dispatchOnly":self.fail_dispatch,"action":{"success":!self.fail_dispatch,"semanticSuccess":false,"semanticStatus":"unverified"}}),
            error: None,
            resolution: None,
        }
    }
    fn verify(&mut self, fact: &ExpectedFact) -> Result<(), String> {
        let state = &self.states[self.cursor.min(self.states.len() - 1)];
        self.cursor += 1;
        verify_expected_fact_state(fact, state)
    }
    fn capture_changed_baseline(&mut self, _fact: &ExpectedFact) -> Result<Value, String> {
        let capture = self
            .changed_captures
            .get(self.changed_cursor.min(self.changed_captures.len() - 1))
            .cloned()
            .unwrap();
        self.changed_cursor += 1;
        Ok(capture)
    }
    fn change_poll_interval(&self) -> std::time::Duration {
        std::time::Duration::ZERO
    }
    fn change_timeout(&self) -> std::time::Duration {
        std::time::Duration::from_millis(20)
    }
}

fn semantic_doc(actions: Value) -> AxnDocument {
    serde_json::from_value(json!({"version":2,"actions":actions})).unwrap()
}

#[test]
fn changed_captures_before_dispatch_and_dispatch_only_can_succeed_causally() {
    let doc = semantic_doc(json!([{
        "id":"click","tool":"click","target":{"app":"Example","name":"button","locator":{"role":"AXButton"}},
        "expects":[{"id":"click.changed.1","kind":"changed","target":{"app":"Example","locator":{"role":"AXWindow"}}}]
    }]));
    let mut dispatcher = SemanticDispatcher {
        states: vec![Map::new()],
        cursor: 0,
        dispatched: 0,
        fail_dispatch: true,
        changed_captures: vec![json!({"value":"before"}), json!({"value":"after"})],
        changed_cursor: 0,
    };
    let result = AxnRunner::new(&mut dispatcher)
        .run(
            &doc,
            &Map::new(),
            RunOptions {
                dry_run: Some(false),
                continue_on_error: Some(false),
            },
        )
        .unwrap();
    assert!(result.success);
    assert!(result.trace[0].success);
    assert_eq!(dispatcher.dispatched, 1);
}

struct TransportFailureDispatcher {
    changed_captures: Vec<Value>,
    changed_cursor: usize,
}

impl ToolDispatcher for TransportFailureDispatcher {
    fn dispatch(&mut self, _tool: &str, _params: &Map<String, Value>) -> DispatchOutcome {
        DispatchOutcome {
            success: false,
            dispatched_without_semantic_verification: false,
            result: Value::Null,
            error: Some("transport unavailable".into()),
            resolution: None,
        }
    }

    fn verify(&mut self, _fact: &ExpectedFact) -> Result<(), String> {
        Ok(())
    }

    fn capture_changed_baseline(&mut self, _fact: &ExpectedFact) -> Result<Value, String> {
        let capture = self.changed_captures[self.changed_cursor].clone();
        self.changed_cursor += 1;
        Ok(capture)
    }

    fn change_poll_interval(&self) -> std::time::Duration {
        std::time::Duration::ZERO
    }

    fn change_timeout(&self) -> std::time::Duration {
        std::time::Duration::from_millis(20)
    }
}

#[test]
fn transport_failure_cannot_be_rescued_by_a_verifying_postcondition() {
    let doc = semantic_doc(json!([{
        "id":"click","tool":"click","target":{"app":"Example","name":"button","locator":{"role":"AXButton"}},
        "expects":[{"id":"click.changed.1","kind":"changed","target":{"app":"Example","locator":{"role":"AXWindow"}}}]
    }]));
    let mut dispatcher = TransportFailureDispatcher {
        // The second capture would prove the expectation if causal rescue were attempted.
        changed_captures: vec![json!({"value":"before"}), json!({"value":"after"})],
        changed_cursor: 0,
    };
    let result = AxnRunner::new(&mut dispatcher)
        .run(
            &doc,
            &Map::new(),
            RunOptions {
                dry_run: Some(false),
                continue_on_error: Some(false),
            },
        )
        .unwrap();

    assert!(!result.success);
    assert!(!result.trace[0].success);
    assert_eq!(
        result.trace[0].error.as_deref(),
        Some("transport unavailable")
    );
    assert_eq!(dispatcher.changed_cursor, 1);
}

fn dispatch_only(states: Vec<Value>) -> SemanticDispatcher {
    SemanticDispatcher {
        states: states
            .into_iter()
            .map(|state| state.as_object().unwrap().clone())
            .collect(),
        cursor: 0,
        dispatched: 0,
        fail_dispatch: true,
        changed_captures: vec![],
        changed_cursor: 0,
    }
}

fn run_with_defaults<D: ToolDispatcher>(dispatcher: &mut D, doc: &AxnDocument) -> RunResult {
    AxnRunner::new(dispatcher)
        .run(
            doc,
            &Map::new(),
            RunOptions {
                dry_run: None,
                continue_on_error: None,
            },
        )
        .unwrap()
}

#[test]
fn dispatched_step_without_expects_neither_fails_nor_halts() {
    let click = json!({"tool":"click","target":{"app":"Example","name":"button","locator":{"role":"AXButton"}}});
    let doc = semantic_doc(json!([click, click]));
    let mut dispatcher = dispatch_only(vec![json!({})]);
    let result = run_with_defaults(&mut dispatcher, &doc);

    assert!(result.success);
    assert_eq!(dispatcher.dispatched, 2);
    assert_eq!(result.trace.len(), 2);
    for entry in &result.trace {
        assert!(entry.success);
        assert_eq!(entry.error, None);
        // Nothing proved the goal, so the primitive's own unverified report stands.
        let action = &entry.result.as_ref().unwrap()["action"];
        assert_eq!(action["semanticStatus"], "unverified");
        assert_eq!(action["success"], false);
    }
}

#[test]
fn preheld_noncausal_expectation_succeeds_unpromoted() {
    let fact = json!({"id":"first.value.1","kind":"value","target":{"app":"Example","locator":{"role":"AXTextField"}},"state":{"value":"ready"}});
    let follower = json!({"tool":"click","target":{"app":"Example","name":"button","locator":{"role":"AXButton"}},"requires":["first.value.1"]});
    for (case, first, states) in [
        // A click is causal only for a fact that did not already hold; this one did.
        (
            "click",
            json!({"tool":"click","target":{"app":"Example","name":"button","locator":{"role":"AXButton"}},"expects":[fact]}),
            vec![json!({"value":"ready"}); 3],
        ),
        // An invoke with a state fact is outside the causal allowlist altogether.
        (
            "invoke",
            json!({"tool":"invoke","target":{"app":"Example","name":"button","locator":{"role":"AXButton"}},"name":"AXPress","expects":[fact]}),
            vec![json!({"value":"ready"}); 2],
        ),
    ] {
        let doc = semantic_doc(json!([first, follower]));
        let mut dispatcher = dispatch_only(states);
        let result = run_with_defaults(&mut dispatcher, &doc);

        assert!(result.success, "{case}: {:?}", result.trace);
        assert_eq!(dispatcher.dispatched, 2, "{case}");
        assert!(result.trace[0].success, "{case}");
        assert_eq!(result.trace[0].error, None, "{case}");
        assert_eq!(
            result.trace[0].result.as_ref().unwrap()["action"]["semanticStatus"],
            "unverified",
            "{case}: a fact that held before dispatch must not promote the result"
        );
        assert!(
            result.trace[1].success,
            "{case}: the held fact must be established for a later requires"
        );
    }
}

struct RefusingDispatcher {
    dispatched: usize,
}

impl ToolDispatcher for RefusingDispatcher {
    fn dispatch(&mut self, _tool: &str, _params: &Map<String, Value>) -> DispatchOutcome {
        self.dispatched += 1;
        let result = DeliveryOutcome::refusal_result(
            DeliveryPolicy::BackgroundOnly,
            DeliveryRefusal::new(
                DeliveryRefusalReason::ForegroundNotPermitted,
                DeliveryRung::Foreground,
                Some(DeliveryCapability::GlobalInput),
                "click needs the foreground",
            ),
        );
        // The backend adapters' own rule for a delivered-but-unproved action.
        let dispatched_without_semantic_verification =
            result["dispatchSuccess"] == true && result["success"] == false;
        DispatchOutcome {
            success: result["success"].as_bool().unwrap_or(true),
            dispatched_without_semantic_verification,
            result,
            error: None,
            resolution: None,
        }
    }

    fn verify(&mut self, _fact: &ExpectedFact) -> Result<(), String> {
        Ok(())
    }
}

#[test]
fn refused_step_still_halts_replay() {
    let click = json!({"tool":"click","target":{"app":"Example","name":"button","locator":{"role":"AXButton"}}});
    let doc = semantic_doc(json!([click, click]));
    let mut dispatcher = RefusingDispatcher { dispatched: 0 };
    let result = run_with_defaults(&mut dispatcher, &doc);

    assert!(!result.success);
    assert_eq!(dispatcher.dispatched, 1);
    assert_eq!(result.trace.len(), 1);
    assert!(!result.trace[0].success);
    assert_eq!(result.trace[0].error.as_deref(), Some("action failed"));
    assert_eq!(
        result.trace[0].result.as_ref().unwrap()["dispatchSuccess"],
        false
    );
}

/// The parity case measured against the Swift daemon: a recorded Calculator sum, no `expects`
/// on any step, replays every step under the default options.
#[test]
fn swift_0_3_6_calculator_recording_replays_every_step_under_defaults() {
    let doc = AxnCodec::parse(include_str!(
        "../fixtures/swift-calculator-recording-0.3.6.axn"
    ))
    .unwrap();
    let mut dispatcher = dispatch_only(vec![json!({})]);
    let result = run_with_defaults(&mut dispatcher, &doc);

    assert!(result.success, "{:?}", result.trace);
    assert_eq!(dispatcher.dispatched, 4);
    assert_eq!(result.trace.len(), 4);
    assert!(
        result
            .trace
            .iter()
            .all(|entry| entry.success && entry.error.is_none())
    );
}

#[test]
fn requires_reverifies_the_established_fact_before_dispatch() {
    let fact = json!({"id":"first.value.1","kind":"value","target":{"app":"Example","locator":{"role":"AXTextField"}},"state":{"value":"ready"}});
    let doc = semantic_doc(json!([
        {"tool":"click","target":{"app":"Example","name":"button","locator":{"role":"AXButton"}},"expects":[fact]},
        {"tool":"click","target":{"app":"Example","name":"button","locator":{"role":"AXButton"}},"requires":["first.value.1"]}
    ]));
    let mut dispatcher = SemanticDispatcher {
        states: vec![
            json!({"value":"ready"}).as_object().unwrap().clone(),
            json!({"value":"ready"}).as_object().unwrap().clone(),
            json!({"value":"stale"}).as_object().unwrap().clone(),
        ],
        cursor: 0,
        dispatched: 0,
        fail_dispatch: false,
        changed_captures: vec![],
        changed_cursor: 0,
    };
    let result = AxnRunner::new(&mut dispatcher)
        .run(
            &doc,
            &Map::new(),
            RunOptions {
                dry_run: Some(false),
                continue_on_error: Some(false),
            },
        )
        .unwrap();
    assert!(!result.success);
    assert_eq!(dispatcher.dispatched, 1);
    assert!(
        result.trace[1]
            .error
            .as_deref()
            .unwrap()
            .contains("expectation failed")
    );
}

#[test]
fn expanded_swift_fixture_prepares_every_parameter_type_without_dispatch() {
    let doc = AxnCodec::parse(include_str!("../fixtures/swift-user-recording-v2.yaml")).unwrap();
    let mut dispatcher = NoDispatch;
    let mut runner = AxnRunner::new(&mut dispatcher)
        .with_source("op", |source: &str| {
            Ok((source == "op://Engineering/Axon/token").then(|| "fixture-secret".into()))
        })
        .with_source("env", |source: &str| {
            Ok((source == "env://AXON_REPORT_PATH").then(|| "/tmp/report".into()))
        });
    let args = serde_json::from_value(json!({"recipient":"Ada"})).unwrap();
    let result = runner
        .run(
            &doc,
            &args,
            RunOptions {
                dry_run: Some(true),
                continue_on_error: Some(true),
            },
        )
        .unwrap();
    assert!(result.dry_run);
    assert_eq!(result.trace.len(), 5);
    assert_eq!(
        result.trace[0].result.as_ref().unwrap()["text"],
        "Send /tmp/report/2026-08-12 to Ada <owner@example.com> after 3 tries"
    );
    assert_eq!(
        result.trace[1].result,
        Some(Value::String("<redacted: contains-secret>".into()))
    );
    assert!(result.trace.iter().all(|entry| {
        serde_json::to_string(entry)
            .unwrap()
            .find("fixture-secret")
            .is_none()
    }));
}

#[test]
fn expected_fact_references_resolve_and_failed_causal_facts_stay_unverified() {
    let doc: AxnDocument = serde_json::from_value(json!({
        "version": 2,
        "args": [{"name":"api_token","type":"secret"}],
        "actions": [{
            "tool":"write_value",
            "target":{"app":"Example","name":"field","locator":{"role":"AXTextField"}},
            "value":"{{api_token}}",
            "expects":[{"id":"secret.value","kind":"value","target":{"app":"Example","locator":{"role":"AXTextField"}},"state":{"value":{"contains":"{{api_token}}"}}}]
        }]
    })).unwrap();
    let mut dispatcher = SemanticDispatcher {
        states: vec![
            json!({"value":"prefix fixture-secret suffix"})
                .as_object()
                .unwrap()
                .clone(),
        ],
        cursor: 0,
        dispatched: 0,
        fail_dispatch: false,
        changed_captures: vec![],
        changed_cursor: 0,
    };
    let args = serde_json::from_value(json!({"api_token":"fixture-secret"})).unwrap();
    let result = AxnRunner::new(&mut dispatcher)
        .run(
            &doc,
            &args,
            RunOptions {
                dry_run: None,
                continue_on_error: None,
            },
        )
        .unwrap();
    assert!(result.success);
    assert!(
        !serde_json::to_string(&result)
            .unwrap()
            .contains("fixture-secret")
    );

    let mut mismatch_dispatcher = SemanticDispatcher {
        states: vec![
            json!({"value":"prefix fixture-secret suffix"})
                .as_object()
                .unwrap()
                .clone(),
        ],
        cursor: 0,
        dispatched: 0,
        fail_dispatch: false,
        changed_captures: vec![],
        changed_cursor: 0,
    };
    let mut mismatch_doc = doc.clone();
    mismatch_doc.actions[0].expects[0].fields["state"]["value"] = json!({"equals":"{{api_token}}"});
    let mismatch = AxnRunner::new(&mut mismatch_dispatcher)
        .run(
            &mismatch_doc,
            &args,
            RunOptions {
                dry_run: None,
                continue_on_error: None,
            },
        )
        .unwrap();
    assert!(!mismatch.success);
    assert_eq!(
        mismatch.trace[0].error.as_deref(),
        Some("<redacted: contains-secret>")
    );
    assert!(
        !serde_json::to_string(&mismatch)
            .unwrap()
            .contains("fixture-secret")
    );

    let failed_doc = semantic_doc(json!([{
        "tool":"click",
        "target":{"app":"Example","name":"button","locator":{"role":"AXButton"}},
        "expects":[{"id":"value","kind":"value","target":{"app":"Example","locator":{"role":"AXTextField"}},"state":{"value":"after"}}]
    }]));
    let mut failed_dispatcher = SemanticDispatcher {
        states: vec![
            json!({"value":"before"}).as_object().unwrap().clone(),
            json!({"value":"before"}).as_object().unwrap().clone(),
        ],
        cursor: 0,
        dispatched: 0,
        fail_dispatch: true,
        changed_captures: vec![],
        changed_cursor: 0,
    };
    let failed = AxnRunner::new(&mut failed_dispatcher)
        .run(
            &failed_doc,
            &Map::new(),
            RunOptions {
                dry_run: None,
                continue_on_error: None,
            },
        )
        .unwrap();
    assert!(!failed.success);
    assert_eq!(
        failed.trace[0].result.as_ref().unwrap()["action"]["success"],
        false
    );
    assert_eq!(
        failed.trace[0].result.as_ref().unwrap()["action"]["semanticStatus"],
        "unverified"
    );
}

#[test]
fn relative_dates_match_swift_coercion() {
    let doc: AxnDocument = serde_json::from_value(json!({
        "version":2,
        "args":[{"name":"run_date","type":"date"}],
        "actions":[{"tool":"keyboard","text":"{{run_date}}"}]
    }))
    .unwrap();
    for (input, expected) in [
        ("today", chrono::Local::now().format("%Y-%m-%d").to_string()),
        (
            "yesterday",
            (chrono::Local::now() - chrono::Duration::days(1))
                .format("%Y-%m-%d")
                .to_string(),
        ),
    ] {
        let mut dispatcher = NoDispatch;
        let args = serde_json::from_value(json!({"run_date":input})).unwrap();
        let result = AxnRunner::new(&mut dispatcher)
            .run(
                &doc,
                &args,
                RunOptions {
                    dry_run: Some(true),
                    continue_on_error: None,
                },
            )
            .unwrap();
        assert_eq!(result.trace[0].result.as_ref().unwrap()["text"], expected);
    }
}

#[test]
fn notes_round_trip_but_do_not_dispatch() {
    let doc = AxnCodec::parse(
        "version: 2\nactions:\n- id: n001\n  note: explain this step\n  color: blue\n- tool: keyboard\n  app: Example\n  key: Return\n",
    )
    .unwrap();
    assert_eq!(doc.actions[0].params["color"], "blue");
    let mut dispatcher = NoDispatch;
    let result = AxnRunner::new(&mut dispatcher)
        .run(
            &doc,
            &Map::new(),
            RunOptions {
                dry_run: Some(true),
                continue_on_error: None,
            },
        )
        .unwrap();
    assert_eq!(result.trace.len(), 1);
    assert_eq!(result.trace[0].tool, "keyboard");
}
