//! Pure semantic comparison of named accessibility snapshots.
//!
//! Ambiguous names are paired only at the same candidate ordinal and only when their identity
//! keys agree. Duplicate order is a conservative correspondence hint; it is never permission to
//! pair unrelated controls.

use crate::{
    Node, SemanticElementName, SemanticNameResolution, Snapshot, redact_snapshot,
    render_semantic_names,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SemanticDiff {
    pub added: Vec<AddedElement>,
    pub removed: Vec<String>,
    pub changed: Vec<FieldChange>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AddedElement {
    pub name: String,
    pub role: String,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FieldChange {
    pub name: String,
    pub field: String,
    pub from: Value,
    pub to: Value,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DiffPolicy {
    threshold: f64,
}

impl Default for DiffPolicy {
    fn default() -> Self {
        Self { threshold: 0.5 }
    }
}

impl DiffPolicy {
    pub fn new(threshold: f64) -> Result<Self, DiffError> {
        if threshold.is_finite() && (0.0..=1.0).contains(&threshold) {
            Ok(Self { threshold })
        } else {
            Err(DiffError::InvalidThreshold)
        }
    }

    pub fn threshold(self) -> f64 {
        self.threshold
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum DiffClassification {
    Unchanged,
    Diff(SemanticDiff),
    ThresholdExceeded,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum DiffError {
    #[error("diff threshold must be a finite fraction from zero through one")]
    InvalidThreshold,
    #[error("semantic name source index {index} is outside the snapshot preorder")]
    SourceIndexOutOfBounds { index: usize },
    #[error("semantic name source index {index} occurs more than once")]
    DuplicateSourceIndex { index: usize },
    #[error("ambiguous semantic name {name:?} has a malformed candidate label")]
    MalformedCandidateLabel { name: String },
}

struct Entry<'a> {
    semantic: &'a SemanticElementName,
    node: &'a Node,
    ordinal: Option<usize>,
}

/// Compares two snapshots by their raw text and reports the differences with sensitive text
/// withheld, as a full look of each snapshot withholds it.
///
/// A change between two withheld texts is still a change: its `from` and `to` carry the markers,
/// which can be equal.
pub fn classify_semantic_diff(
    baseline_snapshot: &Snapshot,
    baseline_names: &[SemanticElementName],
    fresh_snapshot: &Snapshot,
    fresh_names: &[SemanticElementName],
    policy: DiffPolicy,
) -> Result<DiffClassification, DiffError> {
    let baseline = entries(baseline_snapshot, baseline_names)?;
    let fresh = entries(fresh_snapshot, fresh_names)?;
    let mut baseline_matched = vec![false; baseline.len()];
    let mut fresh_match = vec![None; fresh.len()];

    for (fresh_index, fresh_entry) in fresh.iter().enumerate() {
        if let Some((baseline_index, _)) = baseline
            .iter()
            .enumerate()
            .find(|(index, entry)| !baseline_matched[*index] && compatible(entry, fresh_entry))
        {
            baseline_matched[baseline_index] = true;
            fresh_match[fresh_index] = Some(baseline_index);
        }
    }

    let removed = baseline
        .iter()
        .enumerate()
        .filter(|(index, _)| !baseline_matched[*index])
        .map(|(_, entry)| entry)
        .collect::<Vec<_>>();
    let added = fresh
        .iter()
        .enumerate()
        .filter(|(index, _)| fresh_match[*index].is_none())
        .map(|(_, entry)| entry)
        .collect::<Vec<_>>();
    let changed = fresh_match
        .iter()
        .zip(&fresh)
        .filter_map(|(baseline_index, after)| Some((&baseline[(*baseline_index)?], after)))
        .filter(|(before, after)| {
            compared_fields(before.node, before.node) != compared_fields(after.node, after.node)
        })
        .collect::<Vec<_>>();

    let cost = added.len() + removed.len() + changed.len();
    if cost == 0 {
        return Ok(DiffClassification::Unchanged);
    }
    let denominator = baseline.len().max(fresh.len());
    if denominator != 0 && cost as f64 / denominator as f64 > policy.threshold {
        return Ok(DiffClassification::ThresholdExceeded);
    }

    let baseline_redacted =
        redact_snapshot(&render_semantic_names(baseline_snapshot, baseline_names));
    let fresh_redacted = redact_snapshot(&render_semantic_names(fresh_snapshot, fresh_names));
    let baseline_nodes = preorder(&baseline_redacted);
    let fresh_nodes = preorder(&fresh_redacted);
    Ok(DiffClassification::Diff(SemanticDiff {
        added: added
            .into_iter()
            .map(|entry| {
                let redacted = fresh_nodes[entry.semantic.source_index];
                AddedElement {
                    name: rendered_name(redacted),
                    role: redacted.role.clone(),
                    label: entry.semantic.label.clone(),
                }
            })
            .collect(),
        removed: removed
            .into_iter()
            .map(|entry| rendered_name(baseline_nodes[entry.semantic.source_index]))
            .collect(),
        changed: changed
            .into_iter()
            .flat_map(|(before, after)| {
                field_changes(
                    before.node,
                    baseline_nodes[before.semantic.source_index],
                    after.node,
                    fresh_nodes[after.semantic.source_index],
                )
            })
            .collect(),
    }))
}

fn rendered_name(node: &Node) -> String {
    node.name
        .clone()
        .expect("every compared element had its semantic name rendered")
}

/// Every node in the order `source_index` counts them.
pub(crate) fn preorder(snapshot: &Snapshot) -> Vec<&Node> {
    fn collect<'a>(node: &'a Node, nodes: &mut Vec<&'a Node>) {
        nodes.push(node);
        for child in &node.children {
            collect(child, nodes);
        }
    }
    let mut nodes = Vec::new();
    for (root, _) in snapshot.app.roots() {
        collect(root, &mut nodes);
    }
    nodes
}

fn entries<'a>(
    snapshot: &'a Snapshot,
    names: &'a [SemanticElementName],
) -> Result<Vec<Entry<'a>>, DiffError> {
    let nodes = preorder(snapshot);
    // Menu bars follow the windows in source-index order and are left out of the comparison: a
    // menu item's enabled state follows selection and focus, so it would report a change after
    // every action. Their nodes are still collected so the indices line up.
    let window_nodes = {
        let mut count = 0;
        fn size(node: &Node) -> usize {
            1 + node.children.iter().map(size).sum::<usize>()
        }
        for window in &snapshot.app.windows {
            count += size(&window.root);
        }
        count
    };

    let mut seen = HashSet::new();
    let mut result = Vec::new();
    for semantic in names {
        if !seen.insert(semantic.source_index) {
            return Err(DiffError::DuplicateSourceIndex {
                index: semantic.source_index,
            });
        }
        let node = *nodes
            .get(semantic.source_index)
            .ok_or(DiffError::SourceIndexOutOfBounds {
                index: semantic.source_index,
            })?;
        if semantic.source_index >= window_nodes || is_noise(node) {
            continue;
        }
        let ordinal = match semantic.resolution {
            SemanticNameResolution::Unique => None,
            SemanticNameResolution::Ambiguous => Some(candidate_ordinal(semantic)?),
        };
        result.push(Entry {
            semantic,
            node,
            ordinal,
        });
    }
    Ok(result)
}

fn candidate_ordinal(name: &SemanticElementName) -> Result<usize, DiffError> {
    let prefix = format!("{}-", name.name);
    name.candidate_label
        .as_deref()
        .and_then(|label| label.strip_prefix(&prefix))
        .and_then(|ordinal| ordinal.parse::<usize>().ok())
        .filter(|ordinal| *ordinal > 0)
        .ok_or_else(|| DiffError::MalformedCandidateLabel {
            name: name.name.clone(),
        })
}

fn compatible(left: &Entry<'_>, right: &Entry<'_>) -> bool {
    left.semantic.name == right.semantic.name
        && left.semantic.resolution == right.semantic.resolution
        && left.ordinal == right.ordinal
        && match left.semantic.resolution {
            SemanticNameResolution::Ambiguous => {
                left.semantic.identity_key == right.semantic.identity_key
            }
            SemanticNameResolution::Unique => {
                identity_compatible(&left.semantic.identity_key, &right.semantic.identity_key)
            }
        }
}

fn identity_compatible(left: &str, right: &str) -> bool {
    if left == right {
        return true;
    }
    let left = left.split('\u{1f}').collect::<Vec<_>>();
    let right = right.split('\u{1f}').collect::<Vec<_>>();
    if left.len() < 4 || right.len() < 4 || left[2..left.len() - 1] != right[2..right.len() - 1] {
        return false;
    }
    let left_identifier = left.last().expect("identity key has components");
    let right_identifier = right.last().expect("identity key has components");
    left[0] == right[0]
        || left[1] == right[1]
        || (!left_identifier.is_empty() && left_identifier == right_identifier)
}

fn normalized_role(role: &str) -> String {
    role.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn is_noise(node: &Node) -> bool {
    let role = normalized_role(&node.role);
    if matches!(
        role.as_str(),
        "scrollbar" | "axscrollbar" | "indicator" | "scrollindicator" | "axscrollindicator"
    ) {
        return true;
    }
    matches!(
        role.as_str(),
        "row" | "axrow" | "cell" | "axcell" | "group" | "axgroup" | "container" | "axcontainer"
    ) && [
        &node.title,
        &node.label,
        &node.value,
        &node.description,
        &node.identifier,
    ]
    .into_iter()
    .all(|value| value.as_deref().is_none_or(|value| value.trim().is_empty()))
        && node.actions.is_empty()
}

/// The fields a comparison covers. `node` decides which of its fields is the label, and every
/// text is read from `text`: the node itself, or the same node redacted.
fn compared_fields(node: &Node, text: &Node) -> [(&'static str, Value); 10] {
    let filled = |value: &Option<String>| value.as_deref().is_some_and(|v| !v.trim().is_empty());
    let label = if filled(&node.title) {
        &text.title
    } else if filled(&node.label) {
        &text.label
    } else {
        &None
    };
    [
        ("role", json!(text.role)),
        ("subrole", json!(text.subrole)),
        ("label", json!(label)),
        ("value", json!(text.value)),
        ("description", json!(text.description)),
        ("identifier", json!(text.identifier)),
        ("actions", json!(text.actions)),
        ("editable", json!(text.editable)),
        ("childCount", json!(text.child_count)),
        ("truncationReason", json!(text.truncation_reason)),
    ]
}

/// The fields whose raw text differs, reported with their redacted text.
fn field_changes(
    before: &Node,
    before_redacted: &Node,
    after: &Node,
    after_redacted: &Node,
) -> Vec<FieldChange> {
    let raw = compared_fields(before, before)
        .into_iter()
        .zip(compared_fields(after, after));
    let redacted = compared_fields(before, before_redacted)
        .into_iter()
        .zip(compared_fields(after, after_redacted));
    raw.zip(redacted)
        .filter(|((from, to), _)| from != to)
        .map(|(_, ((field, from), (_, to)))| FieldChange {
            name: rendered_name(after_redacted),
            field: field.into(),
            from,
            to,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Application, Rect, SemanticNameDeriver, SnapshotId, Window};

    fn node(role: &str, label: Option<&str>) -> Node {
        Node {
            role: role.into(),
            subrole: None,
            name: None,
            title: None,
            label: label.map(Into::into),
            value: None,
            description: None,
            identifier: None,
            actions: vec![],
            frame: None,
            editable: false,
            focused: None,
            enabled: None,
            checked: None,
            children: vec![],
            child_count: None,
            truncation_reason: None,
        }
    }
    fn snapshot(id: &str, children: Vec<Node>) -> Snapshot {
        let mut root = node("window", Some("Main"));
        root.children = children;
        Snapshot {
            id: SnapshotId(id.into()),
            app: Application {
                process_id: None,
                name: "Fixture".into(),
                identifier: Some("fixture.app".into()),
                menu_bars: Vec::new(),
                windows: vec![Window {
                    title: Some("Main".into()),
                    root,
                }],
            },
        }
    }
    fn classify(before: &Snapshot, after: &Snapshot) -> DiffClassification {
        classify_semantic_diff(
            before,
            &SemanticNameDeriver::derive(before),
            after,
            &SemanticNameDeriver::derive(after),
            DiffPolicy::default(),
        )
        .unwrap()
    }

    #[test]
    fn menu_bar_changes_are_not_changes_to_the_application() {
        let mut copy = node("AXMenuItem", Some("Copy"));
        copy.enabled = Some(false);
        let mut edit = node("AXMenuBarItem", Some("Edit"));
        edit.children = vec![copy];
        let mut bar = node("AXMenuBar", None);
        bar.children = vec![edit];
        let mut before = snapshot("s1", vec![node("button", Some("Save"))]);
        before.app.menu_bars = vec![bar];

        let mut after = before.clone();
        after.id = SnapshotId("s2".into());
        after.app.menu_bars[0].children[0].children[0].enabled = Some(true);
        assert_eq!(classify(&before, &after), DiffClassification::Unchanged);

        after.app.windows[0].root.children[0].value = Some("edited".into());
        assert_ne!(classify(&before, &after), DiffClassification::Unchanged);
    }

    #[test]
    fn value_null_transitions_and_action_order_retain_wire_types() {
        let before = snapshot("s1", vec![node("textField", Some("Search"))]);
        let mut filled = node("textField", Some("Search"));
        filled.value = Some("axon".into());
        filled.actions = vec!["focus".into(), "setValue".into()];
        let after = snapshot("s2", vec![filled]);
        let DiffClassification::Diff(diff) = classify(&before, &after) else {
            panic!()
        };
        assert_eq!(diff.changed[0].field, "value");
        assert_eq!(diff.changed[0].from, Value::Null);
        assert_eq!(diff.changed[0].to, json!("axon"));
        assert_eq!(diff.changed[1].to, json!(["focus", "setValue"]));

        let DiffClassification::Diff(reverse) = classify(&after, &before) else {
            panic!()
        };
        assert_eq!(reverse.changed[0].from, json!("axon"));
        assert_eq!(reverse.changed[0].to, Value::Null);
    }

    const CREDENTIAL: &str = "<redacted: auth-credential>";
    const PII: &str = "<redacted: pii-identifier>";

    fn field(role: &str, label: &str, value: Option<&str>) -> Node {
        Node {
            value: value.map(Into::into),
            ..node(role, Some(label))
        }
    }
    fn diff(before: &Snapshot, after: &Snapshot) -> SemanticDiff {
        match classify(before, after) {
            DiffClassification::Diff(diff) => diff,
            other => panic!("expected a diff, got {other:?}"),
        }
    }

    #[test]
    fn changed_values_are_withheld_by_label_role_and_pattern() {
        for (role, label, value, expected) in [
            ("AXTextField", "API key", "hunter2", CREDENTIAL),
            ("AXSecureTextField", "Entry", "swordfish", CREDENTIAL),
            ("AXTextField", "Contact", "ada@example.com", PII),
            ("AXTextField", "City", "Paris", "Paris"),
        ] {
            let empty = snapshot("s1", vec![field(role, label, None)]);
            let filled = snapshot("s2", vec![field(role, label, Some(value))]);
            let entered = diff(&empty, &filled);
            assert_eq!(entered.changed.len(), 1, "{label}");
            assert_eq!(entered.changed[0].field, "value");
            assert_eq!(entered.changed[0].from, Value::Null);
            assert_eq!(entered.changed[0].to, expected);
            let cleared = diff(&filled, &empty);
            assert_eq!(cleared.changed[0].from, expected);
            assert_eq!(cleared.changed[0].to, Value::Null);
        }
    }

    #[test]
    fn a_changed_value_is_withheld_by_the_platforms_password_mark() {
        for (role, subrole) in [
            ("AXTextField", "AXSecureTextField"),
            ("Edit", crate::UIA_PASSWORD_SUBROLE),
            ("text box", crate::ATSPI_PASSWORD_SUBROLE),
        ] {
            let tree = |id: &str, value: &str| {
                let mut password = field(role, "Entry", Some(value));
                password.subrole = Some(subrole.into());
                snapshot(id, vec![password])
            };
            let changed = diff(&tree("s1", "swordfish"), &tree("s2", "marlin")).changed;
            assert_eq!(changed.len(), 1, "{subrole}");
            assert_eq!(changed[0].from, CREDENTIAL);
            assert_eq!(changed[0].to, CREDENTIAL);
        }
    }

    #[test]
    fn a_change_between_two_withheld_values_is_still_a_change() {
        let before = snapshot("s1", vec![field("AXTextField", "API key", Some("hunter2"))]);
        let after = snapshot("s2", vec![field("AXTextField", "API key", Some("hunter3"))]);
        let changed = diff(&before, &after).changed;
        assert_eq!(changed.len(), 1);
        assert_eq!(changed[0].from, CREDENTIAL);
        assert_eq!(changed[0].to, CREDENTIAL);
    }

    #[test]
    fn a_changed_value_is_withheld_for_what_its_ancestors_are_called() {
        let tree = |id: &str, value: &str| {
            let mut panel = node("AXGroup", Some("Recovery codes"));
            panel.description = Some("recovery code".into());
            panel.children = vec![field("AXTextField", "First", Some(value))];
            snapshot(id, vec![panel])
        };
        let changed = diff(&tree("s1", "alpha"), &tree("s2", "bravo")).changed;
        assert_eq!(changed[0].from, CREDENTIAL);
        assert_eq!(changed[0].to, CREDENTIAL);
    }

    #[test]
    fn a_changed_label_is_withheld_by_pattern() {
        let tree = |id: &str, label: &str| {
            let mut contact = node("AXButton", Some(label));
            contact.identifier = Some("contact".into());
            snapshot(id, vec![contact, node("AXButton", Some("Save"))])
        };
        let before = tree("s1", "ada@example.com");
        let after = tree("s2", "bob@example.com");
        let changed = diff(&before, &after).changed;
        assert_eq!(changed.len(), 1);
        assert_eq!(changed[0].name, "main/contact");
        assert_eq!(changed[0].field, "label");
        assert_eq!(changed[0].from, PII);
        assert_eq!(changed[0].to, PII);
    }

    #[test]
    fn added_and_removed_elements_withhold_labels_and_names() {
        let others = || {
            ["A", "B", "C"]
                .map(|label| node("AXButton", Some(label)))
                .to_vec()
        };
        let without = snapshot("s1", others());

        // With its value withheld, only the element's role is left to call it by.
        let mut secret = node("AXSecureTextField", None);
        secret.value = Some("swordfish".into());
        let mut children = others();
        children.push(secret);
        let added = diff(&without, &snapshot("s2", children)).added;
        assert_eq!(added.len(), 1);
        assert_eq!(added[0].label, "AXSecureTextField");
        assert_eq!(added[0].name, "main/axsecuretextfield");

        let mut children = others();
        children.push(node("AXButton", Some("415-555-2671")));
        let with = snapshot("s3", children);
        let added = diff(&without, &with).added;
        assert_eq!(added[0].label, "AXButton");
        assert_eq!(added[0].name, "main/axbutton");
        assert_eq!(diff(&with, &without).removed, ["main/axbutton"]);
    }

    #[test]
    fn frame_and_canonical_noise_are_unchanged() {
        let mut moving = node("button", Some("Save"));
        moving.frame = Some(Rect {
            x: 1.0,
            y: 2.0,
            width: 3.0,
            height: 4.0,
        });
        let before = snapshot(
            "s1",
            vec![
                moving.clone(),
                node("AXScrollBar", None),
                node("group", None),
            ],
        );
        moving.frame.as_mut().unwrap().x = 50.0;
        let after = snapshot("s2", vec![moving, node("scroll-indicator", None)]);
        assert_eq!(classify(&before, &after), DiffClassification::Unchanged);
    }

    #[test]
    fn invalid_sources_and_identity_reuse_are_conservative() {
        let before = snapshot("s1", vec![node("button", Some("Save"))]);
        let after = before.clone();
        let mut names = SemanticNameDeriver::derive(&before);
        names[0].source_index = 99;
        assert!(matches!(
            classify_semantic_diff(
                &before,
                &names,
                &after,
                &SemanticNameDeriver::derive(&after),
                DiffPolicy::default()
            ),
            Err(DiffError::SourceIndexOutOfBounds { .. })
        ));

        let baseline_names = SemanticNameDeriver::derive(&before);
        let mut fresh_names = baseline_names.clone();
        fresh_names[1].identity_key =
            "other-role\u{1f}other-label\u{1f}other-lineage\u{1f}other-id".into();
        let DiffClassification::ThresholdExceeded = classify_semantic_diff(
            &before,
            &baseline_names,
            &after,
            &fresh_names,
            DiffPolicy::default(),
        )
        .unwrap() else {
            panic!()
        };
    }

    #[test]
    fn compatible_identity_allows_identifier_changes() {
        let mut before_node = node("button", Some("Save"));
        before_node.identifier = Some("save-old".into());
        let mut after_node = node("button", Some("Save"));
        after_node.identifier = Some("save-new".into());
        let before = snapshot("s1", vec![before_node]);
        let after = snapshot("s2", vec![after_node]);
        let DiffClassification::Diff(diff) = classify(&before, &after) else {
            panic!()
        };
        assert_eq!(diff.changed.len(), 1);
        assert_eq!(diff.changed[0].field, "identifier");
    }

    #[test]
    fn threshold_counts_changed_elements_and_keeps_exact_boundary() {
        let before = snapshot(
            "s1",
            vec![node("button", Some("A")), node("button", Some("B"))],
        );
        let mut changed = node("button", Some("A"));
        changed.value = Some("new".into());
        changed.editable = true;
        let after = snapshot("s2", vec![changed, node("button", Some("B"))]);
        assert!(matches!(
            classify(&before, &after),
            DiffClassification::Diff(_)
        ));

        let over = snapshot(
            "s3",
            vec![node("button", Some("C")), node("button", Some("D"))],
        );
        assert_eq!(
            classify(&before, &over),
            DiffClassification::ThresholdExceeded
        );
        assert_eq!(DiffPolicy::new(0.5).unwrap().threshold(), 0.5);
        assert!(DiffPolicy::new(f64::NAN).is_err());
    }
}
