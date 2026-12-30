use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_SNAPSHOT: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SnapshotId(pub String);

impl SnapshotId {
    pub fn fresh() -> Self {
        Self(format!(
            "s{}",
            NEXT_SNAPSHOT.fetch_add(1, Ordering::Relaxed)
        ))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CaptureBounds {
    /// Maximum descendant depth below each top-level window. `None` uses the backend ceiling.
    pub child_depth: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChildPageRequest {
    pub offset: usize,
    pub limit: Option<usize>,
    pub include_descendants: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChildPageCapture {
    pub snapshot: SnapshotId,
    pub parent: Node,
    /// An element between the parent and the children that the page leaves out, without its own
    /// children: the menu of a macOS menu item. A full look shows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skipped_container: Option<Node>,
    pub offset: usize,
    pub limit: usize,
    /// `None` means the provider could not authoritatively enumerate the direct-child range.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total: Option<usize>,
    pub children: Vec<Node>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SnapshotHandle(pub String);

/// The only public element identity accepted by the cross-platform wire contract.
///
/// Snapshot handles remain an internal backend cache key. Locator evidence may be retained beside
/// a semantic name by a resolver, but neither handles nor standalone locators decode as
/// an interactive element target.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WireElementTarget {
    pub app: String,
    pub name: String,
}

impl WireElementTarget {
    pub fn validate(self) -> Result<Self, WireElementTargetError> {
        if self.app.trim().is_empty() {
            return Err(WireElementTargetError::EmptyApp);
        }
        if self.name.trim().is_empty() {
            return Err(WireElementTargetError::EmptyName);
        }
        Ok(self)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum WireElementTargetError {
    #[error("element target app must not be empty")]
    EmptyApp,
    #[error("element target name must not be empty")]
    EmptyName,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Rect {
    /// Whether this rectangle covers a point, on the half-open convention a window's own edge
    /// follows: the leading edge belongs to the window, the trailing edge to whatever is beyond it.
    ///
    /// One definition, because every backend asks this question of a screen point and two answers
    /// that disagree on an edge disagree about which window a click belongs to.
    pub fn contains(&self, (x, y): (f64, f64)) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.width && y < self.y + self.height
    }

    /// Whether two rectangles describe the same window position, within a tolerance.
    ///
    /// Window geometry read at two moments, or through two subsystems, agrees on coordinate space
    /// but not always to the last fraction of a point. Identity of a window across a capture and a
    /// dispatch is therefore proximity rather than equality.
    pub fn is_close(&self, other: &Rect, tolerance: f64) -> bool {
        (self.x - other.x).abs() <= tolerance
            && (self.y - other.y).abs() <= tolerance
            && (self.width - other.width).abs() <= tolerance
            && (self.height - other.height).abs() <= tolerance
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Node {
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subrole: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identifier: Option<String>,
    #[serde(default)]
    pub actions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame: Option<Rect>,
    #[serde(default)]
    pub editable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focused: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// A menu item's checkmark, set only when the item is marked. Unmarked items and every
    /// element that cannot carry a mark leave it absent rather than `false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked: Option<bool>,
    #[serde(default)]
    pub children: Vec<Node>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncation_reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Window {
    pub title: Option<String>,
    pub root: Node,
}

pub type ProcessId = u32;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Application {
    pub name: String,
    #[serde(skip)]
    pub process_id: Option<ProcessId>,
    #[serde(default)]
    pub identifier: Option<String>,
    #[serde(default)]
    pub windows: Vec<Window>,
    /// Application-level chrome captured beside the windows: the menu bar and, when the
    /// application owns status items, its status-item bar.
    ///
    /// Kept apart from `windows` because it is not a window. A window-less application still has
    /// a menu bar, and that menu bar is how a caller opens a window again, so `windows` stays the
    /// authority on whether the application has one while these roots stay addressable.
    #[serde(default, rename = "menuBars", skip_serializing_if = "Vec::is_empty")]
    pub menu_bars: Vec<Node>,
}

impl Application {
    /// Every captured tree root in observation order, with the window title it belongs to.
    ///
    /// Windows come first, then menu bars. Element indices (snapshot handles and semantic
    /// `source_index`) count through the roots in exactly this order, so every walk that indexes
    /// nodes goes through here.
    pub fn roots(&self) -> impl Iterator<Item = (&Node, Option<&str>)> {
        self.windows
            .iter()
            .map(|window| (&window.root, window.title.as_deref()))
            .chain(self.menu_bars.iter().map(|bar| (bar, None)))
    }

    /// The roots of [`Application::roots`], mutably and in the same order.
    pub fn roots_mut(&mut self) -> impl Iterator<Item = &mut Node> {
        self.windows
            .iter_mut()
            .map(|window| &mut window.root)
            .chain(self.menu_bars.iter_mut())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub id: SnapshotId,
    pub app: Application,
}

/// Stable observable state used to decide whether an action changed an application.
///
/// A snapshot ID identifies a capture, not application state, so it is deliberately absent. The
/// summary otherwise preserves application identity, window metadata, and every node observed in a
/// window. Menu bars are left out: a menu item's enabled state follows selection and focus, so it
/// would make every action look like a change to the application's content.
/// This is the Rust counterpart to Swift's `SnapshotSummary`, extended to the node tree because
/// the cross-platform observation model can expose ordinary control changes directly.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotSummary {
    pub app: SnapshotAppIdentity,
    pub windows: Vec<SnapshotWindowSummary>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotAppIdentity {
    pub name: String,
    pub identifier: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotWindowSummary {
    pub title: Option<String>,
    pub root: Node,
}

impl From<&Snapshot> for SnapshotSummary {
    fn from(snapshot: &Snapshot) -> Self {
        Self {
            app: SnapshotAppIdentity {
                name: snapshot.app.name.clone(),
                identifier: snapshot.app.identifier.clone(),
            },
            windows: snapshot
                .app
                .windows
                .iter()
                .map(|window| SnapshotWindowSummary {
                    title: window.title.clone(),
                    root: window.root.clone(),
                })
                .collect(),
        }
    }
}

impl Snapshot {
    pub fn new(app: Application) -> Self {
        Self {
            id: SnapshotId::fresh(),
            app,
        }
    }
    pub fn handle(&self, index: usize) -> SnapshotHandle {
        SnapshotHandle(format!("{}:{index}", self.id.0))
    }
    pub fn node(&self, index: usize) -> Option<&Node> {
        fn add<'a>(node: &'a Node, nodes: &mut Vec<&'a Node>) {
            nodes.push(node);
            for child in &node.children {
                add(child, nodes);
            }
        }
        let mut nodes = Vec::new();
        for (root, _) in self.app.roots() {
            add(root, &mut nodes);
        }
        nodes.get(index).copied()
    }
    pub fn index_for_handle(&self, handle: &SnapshotHandle) -> Result<usize, HandleError> {
        let (snapshot, index) = handle.0.split_once(':').ok_or(HandleError::Malformed)?;
        if snapshot != self.id.0 {
            return Err(HandleError::Stale {
                expected: self.id.clone(),
                actual: snapshot.into(),
            });
        }
        index.parse().map_err(|_| HandleError::Malformed)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum HandleError {
    #[error("malformed snapshot handle")]
    Malformed,
    #[error("stale snapshot handle from {actual}; current snapshot is {expected:?}")]
    Stale {
        expected: SnapshotId,
        actual: String,
    },
}

#[cfg(test)]
mod summary_tests {
    use super::*;
    use serde_json::json;

    fn snapshot(value: &str) -> Snapshot {
        serde_json::from_value(json!({
            "id": "capture-id",
            "app": {
                "name": "Editor",
                "identifier": "com.example.Editor",
                "windows": [{
                    "title": "Document",
                    "root": {
                        "role": "window",
                        "children": [{"role": "textField", "value": value}]
                    }
                }]
            }
        }))
        .unwrap()
    }

    #[test]
    fn snapshot_summary_ignores_capture_identity_for_identical_observations() {
        let first = snapshot("draft");
        let mut second = first.clone();
        second.id = SnapshotId("another-capture-id".into());

        assert_eq!(
            SnapshotSummary::from(&first),
            SnapshotSummary::from(&second)
        );
    }

    #[test]
    fn snapshot_summary_detects_ordinary_control_changes() {
        let before = snapshot("draft");
        let after = snapshot("saved");

        assert_ne!(
            SnapshotSummary::from(&before),
            SnapshotSummary::from(&after)
        );
    }

    #[test]
    fn process_identity_is_runtime_only() {
        let mut snapshot = snapshot("draft");
        snapshot.app.process_id = Some(42);

        let encoded = serde_json::to_value(&snapshot).unwrap();
        assert_eq!(encoded["app"].get("process_id"), None);
        assert_eq!(encoded["app"].get("processId"), None);

        let decoded: Snapshot = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded.app.process_id, None);
    }
}
