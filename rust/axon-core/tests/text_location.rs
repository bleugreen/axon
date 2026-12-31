use axon_core::{
    RecognizedText, ResolutionStatus, Snapshot, TextLocationResolver, TextLocationSource,
    TextLocationTarget, TextMatcher,
};

/// A Safari-shaped tree: a link with a correct role and frame whose every readable
/// attribute is empty, exactly the node an observation summarises as unreadable.
fn opaque_link_snapshot() -> Snapshot {
    serde_json::from_value(serde_json::json!({
        "id": "text-location-fixture",
        "app": {
            "name": "Example",
            "identifier": "com.example.App",
            "windows": [{
                "title": "Main",
                "root": {
                    "role": "AXWindow",
                    "title": "Main",
                    "frame": {"x": 50.0, "y": 60.0, "width": 500.0, "height": 400.0},
                    "children": [{
                        "role": "AXLink",
                        "frame": {"x": 100.0, "y": 50.0, "width": 80.0, "height": 20.0},
                        "children": []
                    }]
                }
            }]
        }
    }))
    .expect("fixture snapshot parses")
}

fn target(source: TextLocationSource) -> TextLocationTarget {
    TextLocationTarget {
        app: "com.example.App".into(),
        text: TextMatcher::Exact {
            value: "719 comments".into(),
            case_sensitive: false,
        },
        source,
    }
}

#[test]
fn ax_source_counts_opaque_nodes_when_nothing_matches() {
    let snapshot = opaque_link_snapshot();
    let resolution = TextLocationResolver::resolve(&target(TextLocationSource::Ax), &snapshot, &[]);

    assert_eq!(resolution.status, ResolutionStatus::Missing);
    // The window carries a title, so only the link itself is opaque.
    assert_eq!(resolution.opaque_node_count, 1);
}

#[test]
fn screenshot_source_never_pays_for_the_opaque_count() {
    let snapshot = opaque_link_snapshot();
    let resolution =
        TextLocationResolver::resolve(&target(TextLocationSource::Screenshot), &snapshot, &[]);

    assert_eq!(resolution.status, ResolutionStatus::Missing);
    assert_eq!(resolution.opaque_node_count, 0);
}

#[test]
fn a_successful_ax_match_reports_no_opaque_nodes() {
    let mut snapshot = opaque_link_snapshot();
    snapshot.app.windows[0].root.children[0].title = Some("719 comments".into());
    let resolution = TextLocationResolver::resolve(&target(TextLocationSource::Ax), &snapshot, &[]);

    assert_eq!(resolution.status, ResolutionStatus::Unique);
    assert_eq!(resolution.opaque_node_count, 0);
}

#[test]
fn text_in_value_still_matches_after_the_shared_attribute_list_refactor() {
    let mut snapshot = opaque_link_snapshot();
    snapshot.app.windows[0].root.children[0].value = Some("719 comments".into());
    let resolution = TextLocationResolver::resolve(&target(TextLocationSource::Ax), &snapshot, &[]);

    assert_eq!(resolution.status, ResolutionStatus::Unique);
    assert_eq!(
        resolution.best.expect("unique match").reasons[0]
            .split(' ')
            .next(),
        Some("value")
    );
}

fn contains(text: &str, source: TextLocationSource) -> TextLocationTarget {
    TextLocationTarget {
        app: "com.example.App".into(),
        text: TextMatcher::Contains {
            value: text.into(),
            case_sensitive: false,
        },
        source,
    }
}

const CARD: &str = "Card: 4111 1111 1111 1111";

#[test]
fn text_a_full_look_withholds_is_never_matched() {
    // Withheld by pattern, by the field's own label, by a password mark, and by what the window
    // is called.
    for (window, subrole, title, value, guesses) in [
        ("Main", None, None, CARD, ["4111", "Card:", CARD]),
        (
            "Main",
            None,
            Some("API key"),
            "hunter2",
            ["h", "HUNT", "hunter2"],
        ),
        (
            "Main",
            Some("AXSecureTextField"),
            Some("Vault"),
            "hunter2",
            ["h", "HUNT", "hunter2"],
        ),
        (
            "Reset password",
            None,
            None,
            "hunter2",
            ["h", "HUNT", "hunter2"],
        ),
    ] {
        let mut snapshot = opaque_link_snapshot();
        snapshot.app.windows[0].title = Some(window.into());
        snapshot.app.windows[0].root.title = None;
        let field = &mut snapshot.app.windows[0].root.children[0];
        field.subrole = subrole.map(str::to_owned);
        field.title = title.map(str::to_owned);
        field.value = Some(value.into());
        for guess in guesses {
            for source in [TextLocationSource::Ax, TextLocationSource::Auto] {
                let resolution =
                    TextLocationResolver::resolve(&contains(guess, source), &snapshot, &[]);
                assert_eq!(resolution.status, ResolutionStatus::Missing, "{guess}");
                assert!(resolution.candidates.is_empty());
            }
        }
    }
}

#[test]
fn a_withheld_match_neither_joins_nor_blocks_a_shown_one() {
    let mut snapshot = opaque_link_snapshot();
    let children = &mut snapshot.app.windows[0].root.children;
    children[0].value = Some(CARD.into());
    let mut shown = children[0].clone();
    shown.value = Some("Card: none".into());
    children.push(shown);
    // The withheld element is still found by a text that is shown.
    children[0].title = Some("Billing".into());

    let card =
        TextLocationResolver::resolve(&contains("card:", TextLocationSource::Ax), &snapshot, &[]);
    assert_eq!(card.status, ResolutionStatus::Unique);
    assert_eq!(card.candidates.len(), 1);
    let best = card.best.unwrap();
    assert_eq!(best.matched_text, "Card: none");
    assert_eq!(best.index, 2);
    assert_eq!(best.handle, Some(snapshot.handle(2)));

    let billing =
        TextLocationResolver::resolve(&contains("billing", TextLocationSource::Ax), &snapshot, &[]);
    assert_eq!(billing.best.as_ref().unwrap().index, 1);
    assert!(!serde_json::to_string(&billing).unwrap().contains("4111"));
}

#[test]
fn screen_text_that_look_withholds_is_never_matched() {
    let recognized: Vec<RecognizedText> = [CARD, "Card: none"]
        .into_iter()
        .map(|text| RecognizedText {
            text: text.into(),
            frame: axon_core::Rect {
                x: 0.0,
                y: 0.0,
                width: 10.0,
                height: 10.0,
            },
            confidence: None,
        })
        .collect();
    let resolve = |guess| {
        TextLocationResolver::resolve(
            &contains(guess, TextLocationSource::Screenshot),
            &opaque_link_snapshot(),
            &recognized,
        )
    };
    assert_eq!(resolve("4111").status, ResolutionStatus::Missing);
    let shown = resolve("card:");
    assert_eq!(shown.candidates.len(), 1);
    assert_eq!(shown.best.unwrap().matched_text, "Card: none");
}

#[test]
fn a_match_reports_its_role_as_look_shows_it() {
    let mut snapshot = opaque_link_snapshot();
    let link = &mut snapshot.app.windows[0].root.children[0];
    link.role = "ada@example.com".into();
    link.title = Some("719 comments".into());
    let resolution = TextLocationResolver::resolve(&target(TextLocationSource::Ax), &snapshot, &[]);
    assert_eq!(resolution.best.unwrap().role, "<redacted: pii-identifier>");
}
