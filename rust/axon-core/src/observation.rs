use crate::{
    AppQuery, Application, BackendError, ChildPageCapture, DiffClassification, Node,
    RecognizedText, Rect, SemanticDiff, SemanticElementName, Snapshot, SnapshotHandle, SnapshotId,
    Window, WireElementTarget,
};
use regex::{Regex, RegexSet};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};
use std::sync::{Arc, LazyLock};

/// The canonical image budget for every public `look` surface.
pub const OBSERVATION_SCREENSHOT_MAX_DIMENSION: u32 = 1280;
pub const OBSERVATION_SCREENSHOT_QUALITY: &str = "lossless";
pub const OBSERVATION_SCREENSHOT_MEDIA_TYPE: &str = "image/png";

pub const OBSERVATION_SCREEN_TEXT_MAX_ITEMS: usize = 100;

/// The stable statement a full-application observation carries when the captured application is
/// running with no open top-level window.
///
/// A window-less application still observes successfully — its application-level chrome is what a
/// caller uses to open a window again — so the absence of a window is a fact the envelope has to
/// state rather than something a caller infers from the tree's shape.
pub const OBSERVATION_NOTE_NO_WINDOWS: &str = "no-windows";

/// Replaces every string that matches a credential, financial or personal-data pattern with a marker
/// naming what was withheld.
pub fn redact_observation(value: &mut Value) {
    redact_recursive(value, None, &RedactionContext::default());
}

/// The snapshot with every string replaced that [`redact_observation`] withholds from a full look.
///
/// The whole tree is redacted at once because an element's text can be withheld for what its
/// ancestors, window or application are called.
pub fn redact_snapshot(snapshot: &Snapshot) -> Snapshot {
    redact_snapshot_with(snapshot, redact_observation)
}

fn redact_snapshot_with(snapshot: &Snapshot, redact: impl FnOnce(&mut Value)) -> Snapshot {
    fn take_frames(node: &mut Node, frames: &mut Vec<Option<Rect>>) {
        frames.push(node.frame.take());
        for child in &mut node.children {
            take_frames(child, frames);
        }
    }
    fn restore_frames(node: &mut Node, frames: &mut impl Iterator<Item = Option<Rect>>) {
        node.frame = frames.next().flatten();
        for child in &mut node.children {
            restore_frames(child, frames);
        }
    }
    // Frames stay out of the round trip: JSON has no form for a non-finite coordinate, so a node
    // carrying one would not deserialize.
    let mut unframed = snapshot.clone();
    let mut frames = Vec::new();
    for root in unframed.app.roots_mut() {
        take_frames(root, &mut frames);
    }
    let mut value = serde_json::to_value(&unframed).expect("snapshot serialization cannot fail");
    redact(&mut value);
    let mut redacted: Snapshot =
        serde_json::from_value(value).expect("redaction only replaces strings with strings");
    redacted.app.process_id = snapshot.app.process_id;
    let mut frames = frames.into_iter();
    for root in redacted.app.roots_mut() {
        restore_frames(root, &mut frames);
    }
    redacted
}

fn redact_recursive(value: &mut Value, field: Option<&str>, inherited: &RedactionContext) {
    match value {
        Value::String(text) => {
            if !text.is_empty()
                && let Some(tag) = deterministic_tag(field.unwrap_or_default(), text, inherited)
            {
                *text = format!("<redacted: {tag}>");
            }
        }
        Value::Array(values) => {
            for value in values {
                redact_recursive(value, field, inherited);
            }
        }
        Value::Object(object) => {
            let context = inherited.within(|key| object.get(key).and_then(Value::as_str));
            for (key, value) in object {
                redact_recursive(value, Some(key), &context);
            }
        }
        _ => {}
    }
}

/// The subrole a Windows backend gives an element whose UI Automation `IsPassword` property is set.
pub const UIA_PASSWORD_SUBROLE: &str = "IsPassword";

/// The subrole a Linux backend gives an element whose AT-SPI role is `PASSWORD_TEXT`, whatever role
/// name its toolkit publishes.
pub const ATSPI_PASSWORD_SUBROLE: &str = "password text";

/// Whether a role or subrole is the platform's own mark for a password field. macOS reports
/// `AXSecureTextField` as the subrole of an ordinary `AXTextField`.
fn marks_secure_field(role: &str) -> bool {
    role == UIA_PASSWORD_SUBROLE
        || role == ATSPI_PASSWORD_SUBROLE
        || role.to_ascii_lowercase().contains("secure")
}

/// What an element and everything above it are called and marked as, as far as that decides which
/// of its text is withheld. The nearest text of each kind wins.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RedactionContext {
    /// Whether this element, or one it sits inside, is a password field.
    secure_field: bool,
    role: Option<String>,
    title: Option<String>,
    label: Option<String>,
    description: Option<String>,
    help: Option<String>,
    identifier: Option<String>,
}

impl RedactionContext {
    /// The context inside something whose serialized fields `text` answers for.
    fn within<'a>(&self, text: impl Fn(&str) -> Option<&'a str>) -> Self {
        let nearest = |key, inherited: &Option<String>| {
            text(key).map(str::to_owned).or_else(|| inherited.clone())
        };
        Self {
            secure_field: self.secure_field
                || ["role", "subrole"]
                    .into_iter()
                    .any(|key| text(key).is_some_and(marks_secure_field)),
            role: nearest("role", &self.role),
            title: nearest("title", &self.title),
            label: nearest("label", &self.label),
            description: nearest("description", &self.description),
            help: nearest("help", &self.help),
            identifier: nearest("identifier", &self.identifier),
        }
    }

    fn within_node(&self, node: &Node) -> Self {
        self.within(|key| match key {
            "role" => Some(&node.role),
            "subrole" => node.subrole.as_deref(),
            "title" => node.title.as_deref(),
            "label" => node.label.as_deref(),
            "description" => node.description.as_deref(),
            "identifier" => node.identifier.as_deref(),
            _ => None,
        })
    }

    /// The context above every element of a full capture, in the order handles are numbered in.
    /// Siblings share theirs.
    pub(crate) fn above_each(snapshot: &Snapshot) -> Vec<Arc<Self>> {
        let app = Arc::new(Self::default().within(|key| match key {
            "identifier" => snapshot.app.identifier.as_deref(),
            _ => None,
        }));
        let mut contexts = Vec::new();
        for window in &snapshot.app.windows {
            let above = app.within(|key| match key {
                "title" => window.title.as_deref(),
                _ => None,
            });
            Self::collect_above(&window.root, &Arc::new(above), &mut contexts);
        }
        for bar in &snapshot.app.menu_bars {
            Self::collect_above(bar, &app, &mut contexts);
        }
        contexts
    }

    fn collect_above(node: &Node, above: &Arc<Self>, contexts: &mut Vec<Arc<Self>>) {
        contexts.push(above.clone());
        if !node.children.is_empty() {
            let below = Arc::new(above.within_node(node));
            for child in &node.children {
                Self::collect_above(child, &below, contexts);
            }
        }
    }

    /// The context above the element a full capture issued `handle` for.
    pub fn above(snapshot: &Snapshot, handle: &SnapshotHandle) -> Option<Arc<Self>> {
        let index = snapshot.index_for_handle(handle).ok()?;
        Self::above_each(snapshot).into_iter().nth(index)
    }
}

/// A child page as a snapshot of its own, rooted at the paged element.
///
/// It keeps what a full look inherits from above that element, because redacting the page's tree
/// alone would show text a full look withholds.
#[derive(Clone, Debug)]
pub struct ChildPage {
    capture: ChildPageCapture,
    snapshot: Snapshot,
    above_parent: Arc<RedactionContext>,
    above_children: Arc<RedactionContext>,
}

impl ChildPage {
    /// `app` identifies the application; the page takes the place of its windows and menu bars.
    /// `above` is the context above the paged element.
    pub fn new(app: Application, above: Arc<RedactionContext>, capture: ChildPageCapture) -> Self {
        let mut above_children = above.within_node(&capture.parent);
        if let Some(container) = &capture.skipped_container {
            above_children = above_children.within_node(container);
        }
        let mut root = capture.parent.clone();
        root.children = capture.children.clone();
        Self {
            snapshot: Snapshot {
                id: capture.snapshot.clone(),
                app: Application {
                    menu_bars: Vec::new(),
                    windows: vec![Window { title: None, root }],
                    ..app
                },
            },
            capture,
            above_parent: above,
            above_children: Arc::new(above_children),
        }
    }

    pub fn snapshot(&self) -> &Snapshot {
        &self.snapshot
    }

    pub fn into_snapshot(self) -> Snapshot {
        self.snapshot
    }

    /// The context above every element of the page, in the order handles are numbered in.
    pub(crate) fn above_each(&self) -> Vec<Arc<RedactionContext>> {
        let mut contexts = vec![self.above_parent.clone()];
        for child in &self.capture.children {
            RedactionContext::collect_above(child, &self.above_children, &mut contexts);
        }
        contexts
    }

    pub(crate) fn redacted_snapshot(&self) -> Snapshot {
        redact_snapshot_with(&self.snapshot, |value| self.redact(value))
    }

    /// Redacts the serialized page snapshot.
    ///
    /// The contexts apply from the window down. The application's own identifier sits above them
    /// in a full look, so letting it apply after them would hide an ancestor's.
    fn redact(&self, value: &mut Value) {
        const WINDOW: &str = "/app/windows/0";
        const CHILDREN: &str = "/app/windows/0/root/children";
        let mut children = value.pointer_mut(CHILDREN).map(Value::take);
        let mut window = value.pointer_mut(WINDOW).map(Value::take);
        redact_observation(value);
        if let Some(window) = &mut window {
            redact_recursive(window, None, &self.above_parent);
        }
        if let Some(children) = &mut children {
            redact_recursive(children, None, &self.above_children);
        }
        for (path, part) in [(WINDOW, window), (CHILDREN, children)] {
            if let (Some(place), Some(part)) = (value.pointer_mut(path), part) {
                *place = part;
            }
        }
    }
}

fn deterministic_tag(field: &str, value: &str, context: &RedactionContext) -> Option<&'static str> {
    let secret_role = field == "value" && context.secure_field;
    let secret_label = field == "value"
        && [
            context.title.as_deref(),
            context.label.as_deref(),
            context.description.as_deref(),
            context.help.as_deref(),
            context.identifier.as_deref(),
        ]
        .into_iter()
        .flatten()
        .map(normalized_label)
        .any(|label| SECRET_LABELS.iter().any(|needle| label.contains(needle)));
    if secret_role || secret_label || credential_pattern_matches(value) {
        return Some("auth-credential");
    }
    if pii_pattern_matches(value) {
        return Some("pii-identifier");
    }
    if !is_numeric_control_value(field, value, context) && contains_luhn_card(value) {
        return Some("financial-data");
    }
    None
}

const SECRET_LABELS: &[&str] = &[
    "password",
    "passcode",
    "secret",
    "token",
    "private key",
    "recovery code",
    "recovery key",
    "api key",
    "seed phrase",
    "credential",
    "access key",
    "auth key",
];

fn normalized_label(value: &str) -> String {
    value.to_ascii_lowercase().replace(['_', '-', '.'], " ")
}

// Compiled once: redaction visits every string of every observation, and compiling these per
// string cost more than the Accessibility capture itself on a large tree.
static CREDENTIAL_PATTERNS: LazyLock<RegexSet> = LazyLock::new(|| {
    RegexSet::new([
        r"\b(?:github_pat_[A-Za-z0-9_]{20,}|gh[pousr]_[A-Za-z0-9_]{20,})\b",
        r"\bsk-(?:proj-)?[A-Za-z0-9_-]{16,}\b",
        r"\bxox[baprs]-[A-Za-z0-9-]{20,}\b",
        r"\bAKIA[0-9A-Z]{16}\b",
        r"\beyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\b",
        r"-----BEGIN [A-Z ]*PRIVATE KEY-----",
    ])
    .expect("credential redaction patterns are valid")
});

static PII_PATTERNS: LazyLock<RegexSet> = LazyLock::new(|| {
    RegexSet::new([
        r"\b\d{3}-\d{2}-\d{4}\b",
        r"(?i)\b[A-Z0-9._%+-]+@[A-Z0-9.-]+\.[A-Z]{2,}\b",
        r"(?:^|[^0-9])(?:\+1[ .-]?)?(?:\([2-9][0-9]{2}\)|[2-9][0-9]{2})[ .-]?[2-9][0-9]{2}[ .-]?[0-9]{4}(?:$|[^0-9])",
    ])
    .expect("PII redaction patterns are valid")
});

static CARD_CANDIDATE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|[^0-9])((?:[0-9][ -]?){13,19})(?:$|[^0-9])").expect("card regex is valid")
});

fn credential_pattern_matches(value: &str) -> bool {
    CREDENTIAL_PATTERNS.is_match(value)
}

fn pii_pattern_matches(value: &str) -> bool {
    PII_PATTERNS.is_match(value)
}

fn is_numeric_control_value(field: &str, value: &str, context: &RedactionContext) -> bool {
    field == "value"
        && matches!(
            context.role.as_deref(),
            Some("AXScrollBar" | "AXSlider" | "AXValueIndicator")
        )
        && value.trim().parse::<f64>().is_ok()
}

fn contains_luhn_card(value: &str) -> bool {
    CARD_CANDIDATE
        .captures_iter(value)
        .filter_map(|capture| capture.get(1).map(|matched| matched.as_str()))
        .any(|candidate| {
            if candidate.contains('*')
                || candidate.contains('•')
                || candidate.to_ascii_lowercase().contains('x')
            {
                return false;
            }
            let digits: Vec<u32> = candidate
                .chars()
                .filter_map(|char| char.to_digit(10))
                .collect();
            if !(13..=19).contains(&digits.len()) {
                return false;
            }
            let sum: u32 = digits
                .iter()
                .rev()
                .enumerate()
                .map(|(index, digit)| {
                    if index % 2 == 1 {
                        let doubled = digit * 2;
                        if doubled > 9 { doubled - 9 } else { doubled }
                    } else {
                        *digit
                    }
                })
                .sum();
            sum > 0 && sum.is_multiple_of(10)
        })
}

/// A text as `look` shows it, or the marker that replaces it, where only the patterns decide: screen
/// text, roles and action names. An element's value also depends on what stands around it.
pub(crate) fn shown_text(text: &str) -> String {
    let mut value = Value::String(text.to_owned());
    redact_observation(&mut value);
    match value {
        Value::String(shown) => shown,
        _ => unreachable!("redaction only replaces strings with strings"),
    }
}

/// Formats platform OCR results for the public observation contract.
///
/// Geometry remains on RecognizedText for text-location resolution even when frames is false;
/// this boundary alone controls whether frames appear on the wire.
pub fn format_screen_text(recognized: &[RecognizedText], frames: bool) -> Value {
    let mut items: Vec<&RecognizedText> = recognized
        .iter()
        .filter(|item| {
            !item.text.is_empty()
                && item.frame.x.is_finite()
                && item.frame.y.is_finite()
                && item.frame.width.is_finite()
                && item.frame.height.is_finite()
                && item.frame.width > 0.0
                && item.frame.height > 0.0
        })
        .collect();
    items.sort_by(|left, right| {
        left.frame
            .y
            .total_cmp(&right.frame.y)
            .then_with(|| left.frame.x.total_cmp(&right.frame.x))
    });

    Value::Array(
        items
            .into_iter()
            .take(OBSERVATION_SCREEN_TEXT_MAX_ITEMS)
            .map(|item| {
                let mut object = Map::new();
                object.insert("text".into(), Value::String(shown_text(&item.text)));
                if let Some(confidence) = item.confidence.filter(|value| value.is_finite()) {
                    object.insert("confidence".into(), Value::from(confidence));
                }
                if frames {
                    object.insert(
                        "frame".into(),
                        serde_json::to_value(item.frame)
                            .expect("recognized text frame serialization cannot fail"),
                    );
                }
                Value::Object(object)
            })
            .collect(),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LookObservationKind {
    AppList,
    FullApp,
    ChangeCheck,
    ChildPage,
}

/// How deep `app.menuBars` render. With a window open, the window is what the caller came for:
/// only the bar items show, and each menu is reached by paging its bar item. Without one, the
/// menu bar is the whole interface and renders in full. An explicit `depth` wins either way.
/// Rendering never limits naming: every captured menu item stays named and invocable.
const MENU_BAR_DISPLAY_DEPTH_BESIDE_WINDOWS: usize = 1;

fn menu_bar_display_depth(explicit: Option<usize>, has_windows: bool) -> usize {
    match explicit {
        Some(depth) => depth,
        None if has_windows => MENU_BAR_DISPLAY_DEPTH_BESIDE_WINDOWS,
        None => usize::MAX,
    }
}

/// A full-application observation as `look` answers it.
///
/// The process id is added here because `Application` keeps it out of its serialized form. A client
/// needs it to keep addressing the process it observed after another one takes the same name.
pub fn format_snapshot(snapshot: &Snapshot, options: &LookDisplayOptions) -> Value {
    let mut value = serde_json::to_value(snapshot).expect("snapshot serialization cannot fail");
    if let Some(process_id) = snapshot.app.process_id {
        value["app"]["processIdentifier"] = process_id.into();
    }
    let has_windows = !snapshot.app.windows.is_empty();
    format_snapshot_value(value, has_windows, options, redact_observation)
}

/// Display options, the no-windows note, redaction and the debug envelope, applied to a
/// serialized snapshot.
fn format_snapshot_value(
    mut value: Value,
    has_windows: bool,
    options: &LookDisplayOptions,
    redact: impl FnOnce(&mut Value),
) -> Value {
    fn format_node(node: &mut Map<String, Value>, depth: usize, options: &LookDisplayOptions) {
        if !options.frames {
            node.remove("frame");
        }
        if depth == 0 || !options.tree {
            node.remove("children");
            return;
        }
        if let Some(children) = node.get_mut("children").and_then(Value::as_array_mut) {
            for child in children {
                if let Some(child) = child.as_object_mut() {
                    format_node(child, depth - 1, options);
                }
            }
        }
    }
    let depth = options.depth.unwrap_or(usize::MAX);
    let menu_depth = menu_bar_display_depth(options.depth, has_windows);
    if let Some(windows) = value
        .pointer_mut("/app/windows")
        .and_then(Value::as_array_mut)
    {
        for window in windows {
            if let Some(root) = window.get_mut("root").and_then(Value::as_object_mut) {
                format_node(root, depth, options);
            }
        }
    }
    if let Some(menu_bars) = value
        .pointer_mut("/app/menuBars")
        .and_then(Value::as_array_mut)
    {
        for root in menu_bars.iter_mut().filter_map(Value::as_object_mut) {
            format_node(root, menu_depth, options);
        }
    }
    if !has_windows && let Some(object) = value.as_object_mut() {
        object.insert(
            "note".into(),
            Value::String(OBSERVATION_NOTE_NO_WINDOWS.into()),
        );
    }
    redact(&mut value);
    if options.format == LookFormat::Debug {
        let mut envelope = Map::new();
        envelope.insert("format".into(), Value::String("debug".into()));
        envelope.insert("observation".into(), value);
        Value::Object(envelope)
    } else {
        value
    }
}

/// The element index of a page's first child. A page snapshot holds the paged parent at index 0
/// and its children after it in preorder, the order handles are numbered in, so a reader that
/// numbers the `children` forest from here names each node with the handle the backend issued.
pub const CHILD_PAGE_BASE_INDEX: usize = 1;

/// A child page: the paged node's children as rendered JSON nodes, in the same form as the roots
/// of `app.windows` and `app.menuBars` (names applied, display options and redaction honoured),
/// with `baseIndex` for readers that number nodes themselves.
///
/// A node without a semantic name carries its page handle as `handle`. A reader numbering nodes
/// from `baseIndex` can only count the nodes it receives, and a display `depth` drops captured
/// descendants it never sees, which would shift every later count onto another element.
pub fn format_child_page(
    page: &ChildPage,
    parent: &WireElementTarget,
    names: &[SemanticElementName],
    options: &LookDisplayOptions,
) -> Value {
    fn stamp(node: &mut Value, snapshot: &str, index: &mut usize) {
        let own = *index;
        *index += 1;
        let Some(object) = node.as_object_mut() else {
            return;
        };
        if !object.get("name").is_some_and(Value::is_string) {
            object.insert("handle".into(), Value::String(format!("{snapshot}:{own}")));
        }
        if let Some(children) = object.get_mut("children").and_then(Value::as_array_mut) {
            for child in children {
                stamp(child, snapshot, index);
            }
        }
    }
    let capture = &page.capture;
    let rendered = crate::render_semantic_names(&page.snapshot, names);
    let mut value = serde_json::to_value(&rendered).expect("snapshot serialization cannot fail");
    if let Some(children) = value
        .pointer_mut("/app/windows/0/root/children")
        .and_then(Value::as_array_mut)
    {
        let mut index = CHILD_PAGE_BASE_INDEX;
        for child in children {
            stamp(child, &rendered.id.0, &mut index);
        }
    }
    let mut formatted = format_snapshot_value(value, true, options, |value| page.redact(value));
    if options.format == LookFormat::Debug {
        formatted = formatted
            .get_mut("observation")
            .map(Value::take)
            .unwrap_or(Value::Null);
    }
    let children = formatted
        .pointer_mut("/app/windows/0/root/children")
        .map(Value::take)
        .unwrap_or_else(|| Value::Array(Vec::new()));
    let next_offset = capture.total.and_then(|total| {
        let next = capture.offset.saturating_add(capture.children.len());
        (next < total).then_some(next)
    });
    serde_json::json!({
        "format": "children",
        "snapshot": capture.snapshot,
        "parent": parent,
        "offset": capture.offset,
        "limit": capture.limit,
        "total": capture.total,
        "nextOffset": next_offset,
        "baseIndex": CHILD_PAGE_BASE_INDEX,
        "children": children,
    })
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LookFormat {
    #[default]
    Observation,
    Debug,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LookDisplayOptions {
    pub depth: Option<usize>,
    pub tree: bool,
    pub frames: bool,
    pub format: LookFormat,
}

#[derive(Clone, Debug, PartialEq)]
pub enum LookMode {
    AppList {
        all: bool,
    },
    FullApp {
        app: AppQuery,
        child_depth: Option<usize>,
    },
    ChildPage {
        target: WireElementTarget,
        offset: usize,
        limit: Option<usize>,
        direct: bool,
    },
    ChangeCheck {
        app: AppQuery,
        since: SinceToken,
        child_depth: Option<usize>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct LookRequest {
    pub mode: LookMode,
    pub display: LookDisplayOptions,
    pub screenshot: Option<bool>,
    pub screen_text: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("invalid look request: {0}")]
pub struct LookRequestError(pub String);

impl LookRequest {
    pub fn decode(params: &Map<String, Value>) -> Result<Self, LookRequestError> {
        fn number(
            params: &Map<String, Value>,
            key: &str,
        ) -> Result<Option<usize>, LookRequestError> {
            params
                .get(key)
                .map(|v| {
                    v.as_u64()
                        .and_then(|n| usize::try_from(n).ok())
                        .ok_or_else(|| {
                            LookRequestError(format!("{key} must be a nonnegative integer"))
                        })
                })
                .transpose()
        }
        let app = params
            .get("app")
            .map(|value| {
                if let Some(value) = value.as_str() {
                    let process_id = value.strip_prefix("pid:").unwrap_or(value).parse().ok();
                    Ok(AppQuery {
                        process_id,
                        name: process_id.is_none().then(|| value.to_owned()),
                        identifier: None,
                    })
                } else {
                    serde_json::from_value::<AppQuery>(value.clone())
                        .map_err(|error| LookRequestError(format!("app: {error}")))
                }
            })
            .transpose()?;
        let target = params
            .get("target")
            .map(|v| {
                serde_json::from_value::<WireElementTarget>(v.clone())
                    .map_err(|e| LookRequestError(format!("target: {e}")))
                    .and_then(|t| t.validate().map_err(|e| LookRequestError(e.to_string())))
            })
            .transpose()?;
        let since = params
            .get("since")
            .map(|v| {
                v.as_str()
                    .ok_or_else(|| LookRequestError("since must be a string".into()))
                    .and_then(|v| SinceToken::parse(v).map_err(|e| LookRequestError(e.to_string())))
            })
            .transpose()?;
        if app.is_some() && target.is_some() {
            return Err(LookRequestError(
                "app and target are mutually exclusive".into(),
            ));
        }
        let all = params.get("all").and_then(Value::as_bool).unwrap_or(false);
        let direct = params
            .get("direct")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let offset = number(params, "offset")?.unwrap_or(0);
        let raw_limit = number(params, "limit")?;
        let child_depth = number(params, "childDepth")?;
        let depth = number(params, "depth")?;
        let format = match params
            .get("format")
            .and_then(Value::as_str)
            .unwrap_or("observation")
        {
            "observation" => LookFormat::Observation,
            "debug" => LookFormat::Debug,
            value => return Err(LookRequestError(format!("unsupported format {value:?}"))),
        };
        let mode = match (app, target, since) {
            (None, None, None) => {
                reject(
                    params,
                    &[
                        "offset",
                        "limit",
                        "direct",
                        "childDepth",
                        "depth",
                        "tree",
                        "frames",
                        "since",
                    ],
                    "application list",
                )?;
                LookMode::AppList {
                    all: all || format == LookFormat::Debug,
                }
            }
            (Some(app), None, None) => {
                reject(
                    params,
                    &["offset", "limit", "direct", "all"],
                    "full application observation",
                )?;
                LookMode::FullApp { app, child_depth }
            }
            (Some(app), None, Some(since)) => {
                reject(
                    params,
                    &["offset", "limit", "direct", "all"],
                    "change check",
                )?;
                LookMode::ChangeCheck {
                    app,
                    since,
                    child_depth,
                }
            }
            (None, Some(target), None) => {
                reject(
                    params,
                    &["childDepth", "since", "screenshot", "screenText"],
                    "child page",
                )?;
                let limit = if all {
                    raw_limit.filter(|n| *n > 0)
                } else {
                    Some(raw_limit.unwrap_or(24).clamp(1, 24))
                };
                LookMode::ChildPage {
                    target,
                    offset,
                    limit,
                    direct,
                }
            }
            (Some(_), Some(_), None) => unreachable!("app/target exclusivity checked above"),
            (_, _, Some(_)) => {
                return Err(LookRequestError(
                    "since requires app and cannot be combined with target".into(),
                ));
            }
        };
        Ok(Self {
            mode,
            display: LookDisplayOptions {
                depth,
                tree: params
                    .get("tree")
                    .and_then(Value::as_bool)
                    .unwrap_or(format != LookFormat::Debug),
                frames: params
                    .get("frames")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                format,
            },
            screenshot: params.get("screenshot").and_then(Value::as_bool),
            screen_text: params
                .get("screenText")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        })
    }
}

fn reject(params: &Map<String, Value>, keys: &[&str], mode: &str) -> Result<(), LookRequestError> {
    fn is_schema_default(key: &str, value: &Value) -> bool {
        match key {
            "offset" => value.as_u64() == Some(0),
            "direct" | "frames" | "screenText" => value.as_bool() == Some(false),
            "screenshot" => value.as_bool() == Some(true),
            _ => false,
        }
    }
    if let Some(key) = keys.iter().find(|key| {
        params
            .get(**key)
            .is_some_and(|value| !is_schema_default(key, value))
    }) {
        Err(LookRequestError(format!("{key} has no meaning for {mode}")))
    } else {
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct SinceToken(String);

impl<'de> Deserialize<'de> for SinceToken {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::parse(String::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}

impl SinceToken {
    pub fn new(app_identity: &str, snapshot_id: &SnapshotId, observer_sequence: u64) -> Self {
        Self(format!(
            "obs-{}.{}.{}",
            hex_encode(app_identity.as_bytes()),
            hex_encode(snapshot_id.0.as_bytes()),
            observer_sequence
        ))
    }

    pub fn parse(value: impl Into<String>) -> Result<Self, SinceTokenError> {
        let value = value.into();
        validate_since_token(&value)?;
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Where one daemon instance starts numbering its observations.
///
/// A token names an observation only inside the daemon that issued it, but snapshot ids and
/// observation counters both restart with the process, so two daemon lifetimes that capture in the
/// same order would otherwise mint byte-identical tokens. A caller holding a token from before a
/// restart would then have it resolved against a different, newer observation, which is exactly
/// the reinterpretation a token exists to prevent. Starting each instance at an unpredictable point
/// in a 62-bit range makes a collision across lifetimes negligible while leaving the token format
/// unchanged.
pub fn observation_sequence_origin() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or_default(),
    );
    hasher.write_u32(std::process::id());
    hasher.finish() >> 2
}

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn decode_component(value: &str) -> Option<Vec<u8>> {
    if value.is_empty() || !value.len().is_multiple_of(2) {
        return None;
    }
    value
        .as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| {
            std::str::from_utf8(pair)
                .ok()
                .and_then(|digits| u8::from_str_radix(digits, 16).ok())
        })
        .collect()
}

fn validate_since_token(value: &str) -> Result<(), SinceTokenError> {
    let body = value
        .strip_prefix("obs-")
        .ok_or(SinceTokenError::Malformed)?;
    let mut components = body.split('.');
    let app = components
        .next()
        .and_then(decode_component)
        .ok_or(SinceTokenError::Malformed)?;
    let snapshot = components
        .next()
        .and_then(decode_component)
        .ok_or(SinceTokenError::Malformed)?;
    let sequence = components.next().ok_or(SinceTokenError::Malformed)?;
    if components.next().is_some()
        || std::str::from_utf8(&app).ok().is_none_or(str::is_empty)
        || std::str::from_utf8(&snapshot)
            .ok()
            .is_none_or(str::is_empty)
        || sequence.is_empty()
        || sequence.parse::<u64>().is_err()
    {
        return Err(SinceTokenError::Malformed);
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SinceTokenError {
    #[error("malformed observation token")]
    Malformed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LookFallbackNote {
    BaselineExpired,
    DiffExceededThreshold,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum LookSinceResult {
    Unchanged(LookUnchanged),
    Diff(LookDiff),
    Full(LookFull),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LookUnchanged {
    pub app: String,
    #[serde(deserialize_with = "deserialize_true")]
    unchanged: bool,
    pub since: SinceToken,
}

fn deserialize_true<'de, D: Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    let value = bool::deserialize(deserializer)?;
    if value {
        Ok(true)
    } else {
        Err(serde::de::Error::custom("unchanged must be true"))
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LookDiff {
    pub app: String,
    pub since: SinceToken,
    pub diff: SemanticDiff,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LookFull {
    pub app: String,
    pub observation: Snapshot,
    pub since: SinceToken,
    pub note: LookFallbackNote,
}

impl LookSinceResult {
    pub fn unchanged(app: impl Into<String>, since: SinceToken) -> Self {
        Self::Unchanged(LookUnchanged {
            app: app.into(),
            unchanged: true,
            since,
        })
    }

    pub fn diff(app: impl Into<String>, since: SinceToken, diff: SemanticDiff) -> Self {
        Self::Diff(LookDiff {
            app: app.into(),
            since,
            diff,
        })
    }

    pub fn fallback(
        app: impl Into<String>,
        observation: Snapshot,
        since: SinceToken,
        note: LookFallbackNote,
    ) -> Self {
        Self::Full(LookFull {
            app: app.into(),
            observation,
            since,
            note,
        })
    }

    pub fn observation_kind(&self) -> LookObservationKind {
        match self {
            Self::Unchanged(_) | Self::Diff(_) => LookObservationKind::ChangeCheck,
            Self::Full(_) => LookObservationKind::FullApp,
        }
    }
}

/// The answer to a change check, withholding what a full look of `observation` withholds.
///
/// A diff arrives already redacted from [`crate::classify_semantic_diff`].
pub fn look_since_response(
    observation: &Snapshot,
    since: SinceToken,
    comparison: Option<DiffClassification>,
) -> LookSinceResult {
    let observation = redact_snapshot(observation);
    let app = observation.app.name.clone();
    match comparison {
        None => {
            LookSinceResult::fallback(app, observation, since, LookFallbackNote::BaselineExpired)
        }
        Some(DiffClassification::Unchanged) => LookSinceResult::unchanged(app, since),
        Some(DiffClassification::Diff(diff)) => LookSinceResult::diff(app, since, diff),
        Some(DiffClassification::ThresholdExceeded) => LookSinceResult::fallback(
            app,
            observation,
            since,
            LookFallbackNote::DiffExceededThreshold,
        ),
    }
}

pub fn screenshot_requested(explicit: Option<bool>, kind: LookObservationKind) -> bool {
    match kind {
        LookObservationKind::FullApp => explicit.unwrap_or(true),
        LookObservationKind::AppList
        | LookObservationKind::ChangeCheck
        | LookObservationKind::ChildPage => false,
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ScreenshotUnavailable {
    pub code: &'static str,
    pub reason: String,
}

impl ScreenshotUnavailable {
    pub fn from_backend_error(error: BackendError) -> Self {
        match error {
            BackendError::ApplicationNotAnswering { .. } => Self {
                code: "application-not-answering",
                reason: error.to_string(),
            },
            BackendError::Capability { reason, .. } => Self {
                code: "capability-unavailable",
                reason,
            },
            BackendError::CapabilityReason { code, reason, .. } => Self { code, reason },
            BackendError::ApplicationNotFound => Self {
                code: "capture-failed",
                reason: "application not found".into(),
            },
            BackendError::Operation { message, .. }
            | BackendError::StaleHandle { message, .. }
            | BackendError::ActionFailed { message, .. } => Self {
                code: "capture-failed",
                reason: message,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_handle_classification_preserves_operation_display_and_capture_failure_shape() {
        let stale = BackendError::StaleHandle {
            operation: "resolve handle".into(),
            message: "handle is absent".into(),
        };
        let operation = BackendError::Operation {
            operation: "resolve handle".into(),
            message: "handle is absent".into(),
            diagnostic: None,
        };
        assert_eq!(stale.to_string(), operation.to_string());
        let stale = ScreenshotUnavailable::from_backend_error(stale);
        let operation = ScreenshotUnavailable::from_backend_error(operation);
        assert_eq!(stale.code, operation.code);
        assert_eq!(stale.reason, operation.reason);
        assert_eq!(stale.code, "capture-failed");
    }

    #[test]
    fn screenshot_unavailability_uses_explicit_backend_reason_codes() {
        let unavailable =
            ScreenshotUnavailable::from_backend_error(BackendError::CapabilityReason {
                capability: crate::Capability::Screenshot,
                code: "portal-authorization-required",
                reason: "authorization is required".into(),
                diagnostic: None,
            });
        assert_eq!(unavailable.code, "portal-authorization-required");

        let ordinary = ScreenshotUnavailable::from_backend_error(BackendError::Capability {
            capability: crate::Capability::Screenshot,
            reason: "a portal-like word is not classification".into(),
            diagnostic: None,
        });
        assert_eq!(ordinary.code, "capability-unavailable");

        let stuck =
            ScreenshotUnavailable::from_backend_error(BackendError::ApplicationNotAnswering {
                process_id: 4242,
            });
        assert_eq!(stuck.code, "application-not-answering");
        assert!(stuck.reason.contains("4242"), "{}", stuck.reason);
    }

    #[test]
    fn defaults_only_full_app_observations_to_screenshot() {
        assert!(screenshot_requested(None, LookObservationKind::FullApp));
        assert!(!screenshot_requested(None, LookObservationKind::AppList));
        assert!(!screenshot_requested(
            None,
            LookObservationKind::ChangeCheck
        ));
        assert!(!screenshot_requested(None, LookObservationKind::ChildPage));
        assert!(!screenshot_requested(
            Some(false),
            LookObservationKind::FullApp
        ));
        assert!(!screenshot_requested(
            Some(true),
            LookObservationKind::ChangeCheck
        ));
    }
}

#[cfg(test)]
pub(crate) mod since_tests {
    use super::*;
    use crate::{Application, Node, Window};

    pub(crate) fn snapshot() -> Snapshot {
        Snapshot {
            id: SnapshotId("fixture-1".into()),
            app: Application {
                process_id: None,
                name: "Fixture".into(),
                identifier: Some("fixture.app".into()),
                menu_bars: Vec::new(),
                windows: vec![Window {
                    title: Some("Main".into()),
                    root: Node {
                        role: "window".into(),
                        subrole: None,
                        name: None,
                        title: Some("Main".into()),
                        label: None,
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
                    },
                }],
            },
        }
    }

    #[test]
    fn an_observation_names_its_process_only_when_the_backend_knows_it() {
        let options = LookDisplayOptions {
            depth: Some(0),
            tree: true,
            frames: false,
            format: LookFormat::Observation,
        };
        let mut observed = snapshot();
        let unknown = format_snapshot(&observed, &options);
        assert!(unknown["app"].get("processIdentifier").is_none());

        observed.app.process_id = Some(4242);
        // Routers format the snapshot after semantic names are rendered into it.
        let rendered = crate::render_semantic_names(&observed, &[]);
        let known = format_snapshot(&rendered, &options);
        assert_eq!(known["app"]["processIdentifier"], 4242);

        let debug = format_snapshot(
            &rendered,
            &LookDisplayOptions {
                format: LookFormat::Debug,
                ..options
            },
        );
        assert_eq!(debug["observation"]["app"]["processIdentifier"], 4242);
    }

    #[test]
    fn a_windowless_observation_keeps_its_menu_bar_under_the_no_windows_note() {
        let item = Node {
            role: "AXMenuBarItem".into(),
            title: Some("File".into()),
            frame: Some(crate::Rect {
                x: 0.0,
                y: 0.0,
                width: 40.0,
                height: 24.0,
            }),
            children: vec![Node {
                role: "AXMenu".into(),
                ..snapshot().app.windows[0].root.clone()
            }],
            ..snapshot().app.windows[0].root.clone()
        };
        let bar = Node {
            role: "AXMenuBar".into(),
            title: None,
            children: vec![item],
            ..snapshot().app.windows[0].root.clone()
        };
        let mut windowless = snapshot();
        windowless.app.windows.clear();
        windowless.app.menu_bars = vec![bar];

        let full = LookDisplayOptions {
            depth: None,
            tree: true,
            frames: true,
            format: LookFormat::Observation,
        };
        let value = format_snapshot(&windowless, &full);
        assert_eq!(value["note"], OBSERVATION_NOTE_NO_WINDOWS);
        assert_eq!(value["app"]["windows"], serde_json::json!([]));
        assert_eq!(value["app"]["menuBars"][0]["children"][0]["title"], "File");
        // Display options reach the menu bar the way they reach a window.
        let trimmed = format_snapshot(
            &windowless,
            &LookDisplayOptions {
                depth: Some(1),
                frames: false,
                ..full.clone()
            },
        );
        let file = &trimmed["app"]["menuBars"][0]["children"][0];
        assert!(file.get("frame").is_none());
        assert!(file.get("children").is_none());

        // A windowed observation has no note, and an application without menu bars no key.
        let windowed = format_snapshot(&snapshot(), &full);
        assert!(windowed.get("note").is_none());
        assert!(windowed["app"].get("menuBars").is_none());
    }

    #[test]
    fn menu_bars_render_shallow_beside_a_window_and_in_full_without_one() {
        let template = snapshot().app.windows[0].root.clone();
        let bar = Node {
            role: "AXMenuBar".into(),
            title: None,
            children: vec![Node {
                role: "AXMenuBarItem".into(),
                title: Some("File".into()),
                child_count: Some(1),
                children: vec![Node {
                    role: "AXMenu".into(),
                    title: None,
                    child_count: Some(1),
                    children: vec![Node {
                        role: "AXMenuItem".into(),
                        title: Some("New".into()),
                        children: vec![],
                        ..template.clone()
                    }],
                    ..template.clone()
                }],
                ..template.clone()
            }],
            ..template.clone()
        };
        let mut windowed = snapshot();
        windowed.app.menu_bars = vec![bar];
        let mut windowless = windowed.clone();
        windowless.app.windows.clear();
        let at = |depth| LookDisplayOptions {
            depth,
            tree: true,
            frames: true,
            format: LookFormat::Observation,
        };
        let file = |value: &Value| value["app"]["menuBars"][0]["children"][0].clone();

        // Beside a window only the bar items render, each still carrying its child count, and
        // the window renders exactly as it would with no menu bar.
        let shallow = format_snapshot(&windowed, &at(None));
        assert!(file(&shallow).get("children").is_none());
        assert_eq!(file(&shallow)["childCount"], 1);
        assert_eq!(
            shallow["app"]["windows"],
            format_snapshot(&snapshot(), &at(None))["app"]["windows"]
        );

        // Without a window the menu bar is the interface and renders in full.
        let full = format_snapshot(&windowless, &at(None));
        assert_eq!(file(&full)["children"][0]["children"][0]["title"], "New");

        // An explicit depth sets menu bars in both directions.
        let deep = format_snapshot(&windowed, &at(Some(3)));
        assert_eq!(file(&deep)["children"][0]["children"][0]["title"], "New");
        let trimmed = format_snapshot(&windowless, &at(Some(1)));
        assert!(file(&trimmed).get("children").is_none());
    }

    #[test]
    fn checked_reaches_the_wire_only_for_a_marked_item() {
        let template = snapshot().app.windows[0].root.clone();
        let marked = Node {
            role: "AXMenuItem".into(),
            checked: Some(true),
            ..template.clone()
        };
        assert_eq!(serde_json::to_value(&marked).unwrap()["checked"], true);
        let unmarked = serde_json::to_value(&template).unwrap();
        assert!(unmarked.get("checked").is_none());
    }

    #[test]
    fn a_child_page_carries_rendered_nodes_and_their_base_index() {
        let template = snapshot().app.windows[0].root.clone();
        // A nameless group whose only content is a named button: the page must hand the reader
        // the group's subtree, not a summary of it.
        let group = Node {
            role: "AXGroup".into(),
            title: None,
            children: vec![Node {
                role: "AXButton".into(),
                name: Some("main/save".into()),
                title: Some("Save".into()),
                frame: Some(crate::Rect::default()),
                ..template.clone()
            }],
            ..template.clone()
        };
        let page_of = |children| {
            let capture = ChildPageCapture {
                snapshot: SnapshotId("page-1".into()),
                parent: template.clone(),
                skipped_container: None,
                offset: 0,
                limit: 1,
                total: Some(1),
                children,
            };
            ChildPage::new(snapshot().app, Arc::default(), capture)
        };
        let captured = page_of(vec![group]);
        let target = WireElementTarget {
            app: "Fixture".into(),
            name: "main".into(),
        };
        let options = LookDisplayOptions {
            depth: None,
            tree: true,
            frames: false,
            format: LookFormat::Observation,
        };
        let page = format_child_page(&captured, &target, &[], &options);
        assert!(page.get("tree").is_none());
        assert_eq!(page["baseIndex"], CHILD_PAGE_BASE_INDEX);
        assert_eq!(page["total"], 1);
        assert_eq!(page["nextOffset"], Value::Null);
        let button = &page["children"][0]["children"][0];
        assert_eq!(button["name"], "main/save");
        assert!(button.get("frame").is_none(), "display options apply");

        // Nameless page nodes carry their page handle, and those counts survive a display depth
        // that hides a subtree before them: A -> A1 is captured as 1 -> 2, so a nameless B after
        // it is 3 whether or not A1 is shown.
        let nameless = |role: &str, children: Vec<Node>| Node {
            role: role.into(),
            title: None,
            children,
            ..template.clone()
        };
        let trimmed = page_of(vec![
            Node {
                name: Some("main/a".into()),
                ..nameless("AXGroup", vec![nameless("AXGroup", vec![])])
            },
            nameless("AXGroup", vec![]),
        ]);
        let shallow = format_child_page(
            &trimmed,
            &target,
            &[],
            &LookDisplayOptions {
                depth: Some(1),
                ..options.clone()
            },
        );
        assert!(shallow["children"][0].get("children").is_none());
        assert!(shallow["children"][0].get("handle").is_none(), "named");
        assert_eq!(shallow["children"][1]["handle"], "page-1:3");
        assert_eq!(page["children"][0]["handle"], "page-1:1");

        // The debug form pages the same nodes, and an empty page is an empty array.
        let debug = format_child_page(
            &captured,
            &target,
            &[],
            &LookDisplayOptions {
                format: LookFormat::Debug,
                ..options.clone()
            },
        );
        assert_eq!(debug["children"], page["children"]);
        let empty = format_child_page(&page_of(vec![]), &target, &[], &options);
        assert_eq!(empty["children"], serde_json::json!([]));
    }

    /// One element inside each kind of thing that withholds its value, and one that nothing does.
    fn withheld_from_above() -> Snapshot {
        let mut observed = snapshot();
        let plain = Node {
            title: None,
            children: vec![],
            ..observed.app.windows[0].root.clone()
        };
        let text = |value: &str| Node {
            role: "AXStaticText".into(),
            value: Some(value.into()),
            ..plain.clone()
        };
        let inside = |outer: Node, value: &str| Node {
            role: "AXGroup".into(),
            children: vec![Node {
                role: "AXList".into(),
                children: vec![text(value)],
                ..plain.clone()
            }],
            ..outer
        };
        let secret = || Some("Recovery_code".to_owned());
        let titled = Node {
            title: secret(),
            ..plain.clone()
        };
        // A nearer title hides the secret one above it.
        let mut hidden = inside(titled.clone(), "shown beneath a nearer title");
        hidden.children[0].title = Some("Cities".into());
        let root = Node {
            children: vec![
                inside(titled, "hunter title"),
                inside(
                    Node {
                        label: secret(),
                        ..plain.clone()
                    },
                    "hunter label",
                ),
                inside(
                    Node {
                        description: secret(),
                        ..plain.clone()
                    },
                    "hunter description",
                ),
                inside(
                    Node {
                        identifier: secret(),
                        ..plain.clone()
                    },
                    "hunter identifier",
                ),
                inside(
                    Node {
                        subrole: Some("AXSecureTextField".into()),
                        ..plain.clone()
                    },
                    "hunter mark",
                ),
                hidden,
            ],
            ..plain.clone()
        };
        let item = |menu_title: Option<String>, value: &str| Node {
            role: "AXMenuItem".into(),
            children: vec![Node {
                role: "AXMenu".into(),
                title: menu_title,
                children: vec![text(value)],
                ..plain.clone()
            }],
            ..plain.clone()
        };
        observed.app.identifier = Some("com.example.Fixture".into());
        observed.app.windows = vec![
            Window {
                title: Some("Cities".into()),
                root,
            },
            Window {
                title: Some("Reset password".into()),
                root: inside(plain.clone(), "hunter window"),
            },
        ];
        observed.app.menu_bars = vec![Node {
            role: "AXMenuBar".into(),
            children: vec![item(secret(), "hunter menu"), item(None, "shown in a menu")],
            ..plain
        }];
        observed
    }

    #[test]
    fn a_child_page_withholds_exactly_what_a_full_look_withholds() {
        let observed = withheld_from_above();
        let full = redact_snapshot(&observed);
        let printed = serde_json::to_string(&full).unwrap();
        assert!(!printed.contains("hunter"), "{printed}");
        assert!(printed.contains("shown beneath a nearer title"));
        assert!(printed.contains("shown in a menu"));

        let above = RedactionContext::above_each(&observed);
        // The index of each child follows its elder siblings' whole subtrees.
        fn size(node: &Node) -> usize {
            1 + node.children.iter().map(size).sum::<usize>()
        }
        for (index, context) in above.iter().enumerate() {
            let parent = observed.node(index).unwrap();
            let shown = full.node(index).unwrap();
            let mut pages = vec![(None, parent.children.clone(), shown, index + 1)];
            if parent.role == "AXMenuItem" {
                let mut menu = parent.children[0].clone();
                let items = std::mem::take(&mut menu.children);
                pages.push((Some(menu), items, &shown.children[0], index + 2));
            }
            for (skipped_container, children, shown, first_child) in pages {
                let page = ChildPage::new(
                    observed.app.clone(),
                    context.clone(),
                    ChildPageCapture {
                        snapshot: SnapshotId("page".into()),
                        parent: Node {
                            children: vec![],
                            ..parent.clone()
                        },
                        skipped_container,
                        offset: 0,
                        limit: children.len(),
                        total: Some(children.len()),
                        children: children.clone(),
                    },
                );
                assert_eq!(
                    page.redacted_snapshot().app.windows[0].root.children,
                    shown.children
                );
                let mut registry = crate::SemanticNameRegistry::default();
                let names = registry.register_page_with_liveness(&page, |_| true);
                let options = LookDisplayOptions {
                    depth: None,
                    tree: true,
                    frames: true,
                    format: LookFormat::Observation,
                };
                let target = WireElementTarget {
                    app: "Fixture".into(),
                    name: "paged".into(),
                };
                let answer = format_child_page(&page, &target, &names, &options).to_string();
                assert!(!answer.contains("hunter"), "{answer}");

                // What the page hands on to a page of its own elements is what the full look knew.
                let count: usize = children.iter().map(size).sum();
                assert_eq!(page.above_each()[0], *context);
                assert_eq!(
                    page.above_each()[1..],
                    above[first_child..first_child + count]
                );
            }
        }
    }

    #[test]
    fn token_round_trip_and_validation() {
        let token = SinceToken::new("fixture.app", &SnapshotId("s.1/opaque".into()), 42);
        assert!(token.as_str().starts_with("obs-"));
        assert_eq!(SinceToken::parse(token.as_str()).unwrap(), token);
        for malformed in ["bad-00.00.1", "obs-", "obs-zz.00.1", "obs-00.00.no"] {
            assert!(SinceToken::parse(malformed).is_err());
        }
    }

    #[test]
    fn response_forms_are_strict_and_select_screenshot_policy() {
        let token = SinceToken::new("fixture.app", &SnapshotId("fixture-1".into()), 1);
        let unchanged = LookSinceResult::unchanged("Fixture", token.clone());
        assert_eq!(
            unchanged.observation_kind(),
            LookObservationKind::ChangeCheck
        );
        assert!(!screenshot_requested(
            Some(true),
            unchanged.observation_kind()
        ));

        let diff = LookSinceResult::diff("Fixture", token.clone(), SemanticDiff::default());
        assert!(!screenshot_requested(None, diff.observation_kind()));

        for note in [
            LookFallbackNote::BaselineExpired,
            LookFallbackNote::DiffExceededThreshold,
        ] {
            let full = LookSinceResult::fallback("Fixture", snapshot(), token.clone(), note);
            assert!(screenshot_requested(None, full.observation_kind()));
        }
        assert!(
            serde_json::from_str::<LookSinceResult>(
                r#"{"app":"Fixture","unchanged":true,"since":"obs-61.62.1","extra":1}"#
            )
            .is_err()
        );
        assert!(
            serde_json::from_str::<LookSinceResult>(
                r#"{"app":"Fixture","unchanged":true,"since":"garbage"}"#
            )
            .is_err()
        );
        assert!(
            serde_json::from_str::<LookSinceResult>(
                r#"{"app":"Fixture","unchanged":false,"since":"obs-61.62.1"}"#
            )
            .is_err()
        );
    }

    #[test]
    fn missing_baseline_is_a_full_fallback() {
        let token = SinceToken::new("fixture.app", &SnapshotId("fixture-1".into()), 2);
        let result = look_since_response(&snapshot(), token, None);
        assert!(matches!(
            result,
            LookSinceResult::Full(LookFull {
                note: LookFallbackNote::BaselineExpired,
                ..
            })
        ));
    }

    #[test]
    fn full_fallbacks_withhold_exactly_what_a_full_look_withholds() {
        let mut observed = snapshot();
        let template = observed.app.windows[0].root.clone();
        let field = |title: &str, role: &str, value: &str| Node {
            role: role.into(),
            title: Some(title.into()),
            value: Some(value.into()),
            frame: Some(Rect::default()),
            ..template.clone()
        };
        observed.app.windows[0].title = Some("Mail for ada@example.com".into());
        observed.app.windows[0].root.children = vec![
            field("API key", "AXTextField", "hunter2"),
            field("Entry", "AXSecureTextField", "swordfish"),
            field("Contact", "AXTextField", "grace@example.com"),
            field("City", "AXTextField", "Paris"),
        ];
        let look = format_snapshot(
            &observed,
            &LookDisplayOptions {
                depth: None,
                tree: true,
                frames: true,
                format: LookFormat::Observation,
            },
        );
        let values = &look["app"]["windows"][0]["root"]["children"];
        assert_eq!(values[0]["value"], "<redacted: auth-credential>");
        assert_eq!(values[1]["value"], "<redacted: auth-credential>");
        assert_eq!(values[2]["value"], "<redacted: pii-identifier>");
        assert_eq!(values[3]["value"], "Paris");

        let token = SinceToken::new("fixture.app", &observed.id, 2);
        for (comparison, note) in [
            (None, "baseline-expired"),
            (
                Some(DiffClassification::ThresholdExceeded),
                "diff-exceeded-threshold",
            ),
        ] {
            let answer =
                serde_json::to_value(look_since_response(&observed, token.clone(), comparison))
                    .unwrap();
            assert_eq!(answer["note"], note);
            assert_eq!(answer["since"], token.as_str());
            assert_eq!(answer["observation"], look);
        }
    }

    #[test]
    fn a_password_field_is_withheld_by_the_mark_each_platform_reports() {
        let template = snapshot().app.windows[0].root.clone();
        let options = LookDisplayOptions {
            depth: None,
            tree: true,
            frames: false,
            format: LookFormat::Observation,
        };
        for (role, subrole) in [
            ("AXTextField", "AXSecureTextField"),
            ("Edit", UIA_PASSWORD_SUBROLE),
            ("text box", ATSPI_PASSWORD_SUBROLE),
        ] {
            let field = |title: &str, subrole: Option<&str>, value: &str| Node {
                role: role.into(),
                subrole: subrole.map(Into::into),
                title: Some(title.into()),
                value: Some(value.into()),
                ..template.clone()
            };
            let mut password = field("Entry", Some(subrole), "swordfish");
            password.children = vec![Node {
                role: "text".into(),
                title: None,
                value: Some("swordfish".into()),
                ..template.clone()
            }];
            let fields = vec![password, field("Control", None, "Paris")];
            let mut observed = snapshot();
            observed.app.windows[0].root.children = fields.clone();

            let look = format_snapshot(&observed, &options);
            let page = format_child_page(
                &ChildPage::new(
                    observed.app.clone(),
                    Arc::default(),
                    ChildPageCapture {
                        snapshot: observed.id.clone(),
                        parent: template.clone(),
                        skipped_container: None,
                        offset: 0,
                        limit: 2,
                        total: Some(2),
                        children: fields,
                    },
                ),
                &WireElementTarget {
                    app: "Fixture".into(),
                    name: "main".into(),
                },
                &[],
                &options,
            );
            let since = serde_json::to_value(look_since_response(
                &observed,
                SinceToken::new("fixture.app", &observed.id, 2),
                None,
            ))
            .unwrap();
            for (answer, elements) in [
                (&look, &look["app"]["windows"][0]["root"]["children"]),
                (&page, &page["children"]),
                (
                    &since,
                    &since["observation"]["app"]["windows"][0]["root"]["children"],
                ),
            ] {
                assert_eq!(elements[0]["value"], "<redacted: auth-credential>");
                assert_eq!(elements[0]["subrole"], subrole);
                assert_eq!(elements[1]["value"], "Paris");
                assert!(!answer.to_string().contains("swordfish"), "{answer}");
            }
        }
    }

    #[test]
    fn redacting_a_snapshot_keeps_its_process_and_unserializable_frames() {
        let mut observed = snapshot();
        observed.app.process_id = Some(4242);
        observed.app.windows[0].root.frame = Some(Rect {
            x: f64::INFINITY,
            ..Rect::default()
        });
        assert_eq!(redact_snapshot(&observed), observed);
    }
}
