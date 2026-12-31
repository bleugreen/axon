use crate::locator::{Seen, SeenText, quoted_locator};
use crate::{
    AncestorLocator, ChildPage, Locator, LocatorResolver, RedactionContext, Resolution,
    ResolutionStatus, Snapshot, SnapshotHandle, TextMatcher, WireElementTarget,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SemanticNameResolution {
    Unique,
    Ambiguous,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SemanticElementName {
    pub name: String,
    pub role: String,
    pub label: String,
    pub source_index: usize,
    pub segment_count: usize,
    pub character_count: usize,
    pub collision_free: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disambiguation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub candidate_label: Option<String>,
    pub resolution: SemanticNameResolution,
    pub identity_key: String,
}

pub fn render_semantic_names(snapshot: &Snapshot, names: &[SemanticElementName]) -> Snapshot {
    let by_index: HashMap<_, _> = names
        .iter()
        .map(|name| (name.source_index, name.name.clone()))
        .collect();
    let mut rendered = snapshot.clone();
    let mut index = 0;
    fn render(node: &mut crate::Node, index: &mut usize, names: &HashMap<usize, String>) {
        if let Some(name) = names.get(index) {
            node.name = Some(name.clone());
        }
        *index += 1;
        for child in &mut node.children {
            render(child, index, names);
        }
    }

    for root in rendered.app.roots_mut() {
        render(root, &mut index, &by_index);
    }
    rendered
}

#[derive(Clone)]
struct Draft {
    index: usize,
    role: String,
    label: String,
    identifier: Option<String>,
    lineage: Vec<String>,
    human: Vec<bool>,
    segments: Vec<String>,
    collision_free: bool,
    disambiguation: Option<String>,
    candidate_label: Option<String>,
}
impl Draft {
    fn name_holds_placeholder(&self) -> bool {
        self.segments
            .iter()
            .any(|segment| segment.contains(PLACEHOLDER))
    }
    fn holds_placeholder(&self) -> bool {
        self.lineage
            .iter()
            .chain(&self.identifier)
            .any(|text| text.contains(PLACEHOLDER))
    }
}

/// The segments above an element, each with whether a person would recognise it.
#[derive(Clone, Default)]
struct Lineage {
    segments: Vec<String>,
    human: Vec<bool>,
}

/// What a draft holds where an element's text is withheld.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Withheld {
    /// A placeholder no other element shares, so that it collides with nothing.
    Placeholder,
    /// The text that is shown, or failing that the element's role.
    Omitted,
}
/// Starts a placeholder. No slug can contain it.
const PLACEHOLDER: char = '\0';

/// A draft for every nameable element of `redacted`.
fn drafts(redacted: &Snapshot, withheld: Withheld) -> Vec<Draft> {
    let mut drafts = Vec::new();
    let mut index = 0;
    for (root, _) in redacted.app.roots() {
        collect(
            root,
            None,
            &Lineage::default(),
            &redacted.app.name,
            withheld,
            &mut index,
            &mut drafts,
        );
    }
    drafts
}

/// Derives names from the text a full look of the snapshot shows, never from text it withholds.
pub struct SemanticNameDeriver;
impl SemanticNameDeriver {
    pub fn derive(snapshot: &Snapshot) -> Vec<SemanticElementName> {
        Self::derive_redacted(&crate::redact_snapshot(snapshot))
    }

    /// Names the elements of a snapshot that has been redacted.
    ///
    /// Only the redacted snapshot is taken, so no name can change with what a withheld text says.
    /// That would both reveal the text and lose a target when it changes.
    ///
    /// The names are first settled with a placeholder for each withheld text, and every name that
    /// needs no placeholder is kept. The rest are derived again from the text that is shown and
    /// fitted around those.
    fn derive_redacted(redacted: &Snapshot) -> Vec<SemanticElementName> {
        let mut drafts = self::drafts(redacted, Withheld::Placeholder);
        disambiguate(&mut drafts, &HashSet::new());
        if drafts.iter().any(Draft::holds_placeholder) {
            let mut settled: HashMap<_, _> = drafts
                .into_iter()
                .filter(|draft| !draft.name_holds_placeholder())
                .map(|draft| (draft.index, (draft.segments, draft.disambiguation)))
                .collect();
            let (kept, mut renamed): (Vec<_>, Vec<_>) = self::drafts(redacted, Withheld::Omitted)
                .into_iter()
                .partition(|draft| settled.contains_key(&draft.index));
            drafts = kept;
            for draft in &mut drafts {
                (draft.segments, draft.disambiguation) = settled
                    .remove(&draft.index)
                    .expect("kept drafts are settled");
            }
            let taken = groups(&drafts).into_keys().collect();
            disambiguate(&mut renamed, &taken);
            number_collisions(&mut renamed, &taken);
            drafts.append(&mut renamed);
            drafts.sort_by_key(|draft| draft.index);
        }
        report_ambiguity(&mut drafts);
        drafts
            .into_iter()
            .map(|d| {
                let name = d.segments.join("/");
                SemanticElementName {
                    segment_count: d.segments.len(),
                    character_count: name.chars().count(),
                    name,
                    role: d.role.clone(),
                    label: d.label.clone(),
                    source_index: d.index,
                    collision_free: d.collision_free,
                    disambiguation: d.disambiguation,
                    candidate_label: d.candidate_label,
                    resolution: if d.collision_free {
                        SemanticNameResolution::Unique
                    } else {
                        SemanticNameResolution::Ambiguous
                    },
                    identity_key: [
                        d.role,
                        d.label,
                        d.lineage.join("\u{1f}"),
                        d.identifier.unwrap_or_default(),
                    ]
                    .join("\u{1f}"),
                }
            })
            .collect()
    }
}

fn filled(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|v| !v.is_empty())
}
fn is_marker(value: &str) -> bool {
    value.starts_with("<redacted:")
}
fn meaningful(value: Option<&str>) -> Option<String> {
    filled(value).filter(|v| !is_marker(v)).map(str::to_owned)
}
/// The fields an element takes its label from, most preferred first.
const LABEL_FIELDS: [fn(&crate::Node) -> Option<&str>; 4] = [
    |node| node.title.as_deref(),
    |node| node.label.as_deref(),
    |node| node.value.as_deref(),
    |node| node.description.as_deref(),
];
/// The texts an element can take its label from, most preferred first, withheld ones included.
fn label_texts<'a>(node: &'a crate::Node, app_name: &'a str) -> impl Iterator<Item = &'a str> {
    LABEL_FIELDS
        .iter()
        .map(move |field| field(node))
        // Many status items carry no text of their own, only an image; the application they
        // belong to is the name a person knows them by.
        .chain([status_item(node).then_some(app_name)])
        .filter_map(filled)
}
fn generated(v: &str) -> bool {
    let b = v.as_bytes();
    (v.starts_with("_NS:") && v[4..].chars().all(|c| c.is_ascii_digit()))
        || (v.starts_with("<AXUIElement 0x") && v.ends_with('>') && b.len() > 15)
}
pub fn semantic_slug(value: &str, max: usize) -> Option<String> {
    let mut raw = String::new();
    let mut dash = false;
    for c in value
        .nfd()
        .filter(|c| !is_combining_mark(*c))
        .flat_map(char::to_lowercase)
    {
        if c.is_alphanumeric() {
            raw.push(c);
            dash = false;
        } else if !raw.is_empty() && !dash {
            raw.push('-');
            dash = true;
        }
    }
    while raw.ends_with('-') {
        raw.pop();
    }
    if raw.is_empty() {
        return None;
    }
    if raw.chars().count() <= max {
        return Some(raw);
    }
    let prefix: String = raw.chars().take(max).collect();
    let cut = prefix
        .rfind('-')
        .map(|i| &prefix[..i])
        .filter(|s| !s.is_empty())
        .unwrap_or(&prefix);
    Some(cut.to_owned())
}
fn append_distinct(mut v: Vec<String>, s: String) -> Vec<String> {
    if v.last() != Some(&s) {
        v.push(s)
    }
    v
}
/// Whether a node is a status item: the menu-bar extra an application puts on the right of the
/// menu bar, as opposed to one of its own menu bar's items.
fn status_item(node: &crate::Node) -> bool {
    node.role == "AXMenuBarItem" && node.subrole.as_deref() == Some("AXMenuExtra")
}

/// Drafts a name for `node` and everything beneath it.
fn collect(
    node: &crate::Node,
    parent_role: Option<&str>,
    above: &Lineage,
    app_name: &str,
    mode: Withheld,
    index: &mut usize,
    out: &mut Vec<Draft>,
) {
    let own = *index;
    *index += 1;
    let role = node.role.clone();
    let status = status_item(node);
    // A status item on its bar restarts the lineage at `status`, so its menu's items are named
    // `status/<status item>/<item>`. The extras bar is an `AXMenuBar` like the application's own,
    // and sharing `menu/` with it collides wherever the two carry the application's name (Stream
    // Deck's status item and its application menu are both "Stream Deck"). A status item that is
    // the root of a child page keeps page-relative naming like any other paged node.
    let on_status_bar = status && parent_role == Some("AXMenuBar");
    let (lineage, human) = if on_status_bar {
        (vec!["status".to_owned()], vec![true])
    } else {
        (above.segments.clone(), above.human.clone())
    };
    let (lineage, human) = (lineage.as_slice(), human.as_slice());
    let any_identifier = filled(node.identifier.as_deref()).filter(|v| !generated(v));
    let preferred_label = label_texts(node, app_name).next();
    let shown_label = label_texts(node, app_name).find(|v| !is_marker(v));
    let withheld = preferred_label.or(any_identifier).is_some_and(is_marker);
    let shown_identifier = any_identifier.filter(|v| !is_marker(v));
    let shown = shown_label.or(shown_identifier);
    let slug = shown.and_then(|v| semantic_slug(v, 32));
    let placeholder = || Some(format!("{PLACEHOLDER}{own}"));
    let (human_label, identifier) = match mode {
        Withheld::Placeholder if any_identifier.is_some_and(is_marker) => {
            (preferred_label, placeholder())
        }
        Withheld::Placeholder => (preferred_label, shown_identifier.map(str::to_owned)),
        Withheld::Omitted => (shown_label, shown_identifier.map(str::to_owned)),
    };
    let (raw, leaf) = match mode {
        Withheld::Placeholder if withheld => (Some(role.clone()), placeholder()),
        Withheld::Omitted if withheld && slug.is_none() => {
            (Some(role.clone()), semantic_slug(&role, 32))
        }
        _ => (shown.map(str::to_owned), slug),
    };
    let landmark = matches!(
        role.as_str(),
        "menu" | "window" | "toolbar" | "list" | "web"
    )
    .then(|| role.clone());
    let segment = leaf.clone().or(landmark.clone());
    let next = segment
        .clone()
        .map(|s| append_distinct(lineage.to_vec(), s))
        .unwrap_or_else(|| lineage.to_vec());
    let next_human = segment
        .map(|s| {
            if lineage.last() == Some(&s) {
                human.to_vec()
            } else {
                let mut h = human.to_vec();
                h.push(human_label.is_some() || landmark.is_some());
                h
            }
        })
        .unwrap_or_else(|| human.to_vec());
    // A menu bar restarts the lineage at `menu`, so its items are named `menu/<bar item>/<item>`
    // whatever the root above it: the vocabulary the Swift daemon named menus with.
    let (next, next_human) = if role == "AXMenuBar" {
        (vec!["menu".to_owned()], vec![true])
    } else {
        (next, next_human)
    };
    // The namespace and the status item are two segments even when they are spelled alike: a
    // status item called "Status" must not fold into `status` and leave its items unqualified.
    let (next, next_human) = match (on_status_bar, &leaf) {
        (true, Some(leaf)) => (vec!["status".to_owned(), leaf.clone()], vec![true, true]),
        _ => (next, next_human),
    };
    if let (Some(label), Some(leaf)) = (raw, leaf)
        && !matches!(
            role.as_str(),
            "item" | "cell" | "row" | "group" | "scroll" | "splitter"
        )
    {
        let mut l = lineage.to_vec();
        l.push(leaf);
        let segments = l
            .iter()
            .rev()
            .take(3)
            .cloned()
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        out.push(Draft {
            index: own,
            role,
            label,
            identifier,
            lineage: l,
            human: {
                let mut h = human.to_vec();
                h.push(human_label.is_some());
                h
            },
            segments,
            collision_free: true,
            disambiguation: None,
            candidate_label: None,
        });
    }
    let below = Lineage {
        segments: next,
        human: next_human,
    };
    for child in &node.children {
        collect(child, Some(&node.role), &below, app_name, mode, index, out);
    }
}
fn groups(d: &[Draft]) -> HashMap<String, Vec<usize>> {
    let mut g = HashMap::new();
    for (i, x) in d.iter().enumerate() {
        g.entry(x.segments.join("/"))
            .or_insert_with(Vec::new)
            .push(i)
    }
    g
}
/// The drafts that share a name with each other or with one already `taken`, in tree order.
fn collisions(d: &[Draft], taken: &HashSet<String>) -> Vec<Vec<usize>> {
    groups(d)
        .into_iter()
        .filter(|(name, ids)| ids.len() > 1 || taken.contains(name))
        .map(|(_, ids)| ids)
        .collect()
}
/// Qualifies colliding names by ancestor, identifier or role, wherever one tells them apart.
fn disambiguate(d: &mut [Draft], taken: &HashSet<String>) {
    let mut occupied: HashSet<String> =
        groups(d).into_keys().chain(taken.iter().cloned()).collect();
    for ids in collisions(d, taken) {
        let proposals: Vec<_> =
            ids.iter()
                .map(|&i| {
                    let x = &d[i];
                    (x.segments.len() == 3 && x.lineage.len() > 3 && x.human[x.lineage.len() - 4])
                        .then(|| {
                            let mut p = vec![x.lineage[x.lineage.len() - 4].clone()];
                            p.extend(x.segments.clone());
                            p
                        })
                })
                .collect();
        let names: Vec<_> = proposals
            .iter()
            .filter_map(|p| p.as_ref().map(|p| p.join("/")))
            .collect();
        if names.len() == ids.len()
            && names.iter().collect::<HashSet<_>>().len() == ids.len()
            && names.iter().all(|n| !occupied.contains(n))
        {
            for ((&i, p), n) in ids.iter().zip(proposals).zip(names) {
                d[i].segments = p.unwrap();
                d[i].disambiguation = Some("ancestor".into());
                occupied.insert(n);
            }
        }
    }
    qualify(d, taken, &mut occupied, "identifier", |x| {
        x.identifier.as_deref().and_then(|v| {
            if v.starts_with(PLACEHOLDER) {
                Some(v.to_owned())
            } else {
                semantic_slug(v, 24)
            }
        })
    });
    for ids in collisions(d, taken) {
        let counts = ids.iter().fold(HashMap::new(), |mut m, &i| {
            *m.entry(d[i].role.clone()).or_insert(0) += 1;
            m
        });
        if counts.len() > 1 || ids.len() == 1 {
            for i in ids {
                if counts[&d[i].role] == 1 {
                    reserve(d, i, d[i].role.clone(), "role", &mut occupied)
                }
            }
        }
    }
}
/// Numbers the names that still collide, in tree order.
///
/// Withheld text may have been all that told these elements apart, so reporting them ambiguous
/// would leave them with no name to be targeted by.
fn number_collisions(d: &mut [Draft], taken: &HashSet<String>) {
    let mut occupied: HashSet<String> =
        groups(d).into_keys().chain(taken.iter().cloned()).collect();
    for ids in collisions(d, taken) {
        for (ord, i) in ids.into_iter().enumerate() {
            reserve(d, i, (ord + 1).to_string(), "position", &mut occupied);
        }
    }
}
fn report_ambiguity(d: &mut [Draft]) {
    for ids in collisions(d, &HashSet::new()) {
        for (ord, i) in ids.into_iter().enumerate() {
            d[i].collision_free = false;
            d[i].disambiguation = Some("ambiguous".into());
            d[i].candidate_label = Some(format!("{}-{}", d[i].segments.join("/"), ord + 1));
        }
    }
}
fn qualify<F: Fn(&Draft) -> Option<String>>(
    d: &mut [Draft],
    taken: &HashSet<String>,
    occupied: &mut HashSet<String>,
    kind: &str,
    f: F,
) {
    for ids in collisions(d, taken) {
        let vals: Vec<_> = ids.iter().map(|&i| f(&d[i])).collect();
        let mut counts = HashMap::new();
        for v in vals.iter().flatten() {
            *counts.entry(v.clone()).or_insert(0) += 1
        }
        for (&i, v) in ids.iter().zip(vals.iter()) {
            if let Some(v) = v
                && counts[v] == 1
            {
                reserve(d, i, v.clone(), kind, occupied)
            }
        }
    }
}
fn reserve(d: &mut [Draft], i: usize, base: String, kind: &str, occupied: &mut HashSet<String>) {
    let leaf = d[i].segments.last().cloned().unwrap();
    let mut suffix = base.clone();
    let mut n = 0;
    loop {
        let mut p = d[i].segments.clone();
        *p.last_mut().unwrap() = format!("{leaf}-{suffix}");
        let name = p.join("/");
        if !occupied.contains(&name) {
            d[i].segments = p;
            d[i].disambiguation = Some(kind.into());
            occupied.insert(name);
            break;
        }
        n += 1;
        suffix = if n == 1 {
            format!("{}-{kind}", suffix)
        } else {
            format!("{}-{kind}-{n}", base)
        };
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SemanticCandidate {
    pub name: String,
    pub candidate_label: Option<String>,
    pub role: String,
    pub label: String,
    pub locator: Locator,
}
/// The application facts a retained record resolves against.
///
/// Deliberately not the [`crate::Application`] itself. One record exists per named element, and an
/// application owns its whole window tree, so keeping the application in a record retained a
/// complete copy of the observation for every element in it. Only these three fields are ever
/// read; the tree was dead weight, and it was quadratic dead weight.
#[derive(Clone, Debug)]
struct RecordedApp {
    name: String,
    identifier: Option<String>,
    process_id: Option<crate::ProcessId>,
}

impl From<&crate::Application> for RecordedApp {
    fn from(app: &crate::Application) -> Self {
        Self {
            name: app.name.clone(),
            identifier: app.identifier.clone(),
            process_id: app.process_id,
        }
    }
}

#[derive(Clone)]
struct Record {
    target: WireElementTarget,
    app: RecordedApp,
    candidate_label: Option<String>,
    role: String,
    label: String,
    locator: Locator,
    /// The locator as an answer may quote it, when it differs from the one that matches.
    quoted_locator: Option<Box<Locator>>,
    handle: SnapshotHandle,
    above: Arc<RedactionContext>,
}

#[derive(Clone, Debug)]
pub struct SemanticResolutionContext {
    target: WireElementTarget,
    locator: Locator,
    process_id: Option<crate::ProcessId>,
    recorded_snapshot_id: Option<Arc<crate::SnapshotId>>,
    recorded_handle: Option<SnapshotHandle>,
    recorded_above: Option<Arc<RedactionContext>>,
    app: Option<RecordedApp>,
}

impl SemanticResolutionContext {
    pub fn target(&self) -> &WireElementTarget {
        &self.target
    }

    pub fn locator(&self) -> &Locator {
        &self.locator
    }

    pub fn app_name(&self) -> &str {
        self.app.as_ref().map_or(&self.target.app, |app| &app.name)
    }

    pub fn app_identifier(&self) -> Option<&str> {
        self.app.as_ref().and_then(|app| app.identifier.as_deref())
    }

    pub fn process_id(&self) -> Option<crate::ProcessId> {
        self.process_id
    }

    /// Backend-owned retained evidence for operations that can execute against the observed node
    /// without recapturing its whole application.
    pub fn recorded_handle(&self) -> Option<&SnapshotHandle> {
        self.recorded_handle.as_ref()
    }

    /// What stood above the element in the capture that issued [`Self::recorded_handle`].
    pub fn recorded_above(&self) -> Option<&Arc<RedactionContext>> {
        self.recorded_above.as_ref()
    }

    /// The application the name was issued for, without its windows or menu bars.
    pub fn application(&self) -> crate::Application {
        crate::Application {
            name: self.app_name().to_owned(),
            process_id: self.process_id,
            identifier: self.app_identifier().map(str::to_owned),
            windows: Vec::new(),
            menu_bars: Vec::new(),
        }
    }

    /// Bind the same locator to a replacement already verified by the native capture path.
    /// The previous capture's handles and snapshot evidence are not transferable.
    pub fn for_replacement_capture(&self, live: &Snapshot) -> Option<Self> {
        let process_id = live.app.process_id?;
        Some(Self {
            target: self.target.clone(),
            locator: self.locator.clone(),
            process_id: Some(process_id),
            recorded_snapshot_id: None,
            recorded_handle: None,
            recorded_above: None,
            app: Some(RecordedApp::from(&live.app)),
        })
    }

    pub fn resolve(&self, live: &Snapshot) -> SemanticLookup {
        if self
            .process_id
            .is_some_and(|expected| live.app.process_id != Some(expected))
        {
            return SemanticLookup::Missing {
                target: self.target.clone(),
                reason: MissingReason::ProcessChanged,
            };
        }
        let (resolution, locators) = LocatorResolver::resolve_with_locators(&self.locator, live);
        if self.recorded_snapshot_id.as_deref() == Some(&live.id)
            && resolution.status == ResolutionStatus::Unique
            && self.recorded_handle.as_ref().is_some_and(|handle| {
                resolution
                    .best
                    .as_ref()
                    .is_some_and(|best| &best.handle == handle)
            })
        {
            return SemanticLookup::Unique {
                handle: self.recorded_handle.clone().unwrap(),
                resolution,
            };
        }
        lookup_from_resolution(&self.target, resolution, locators)
    }
}

pub enum SemanticSelection {
    Selected(Box<SemanticResolutionContext>),
    Missing {
        target: WireElementTarget,
    },
    Ambiguous {
        target: WireElementTarget,
        candidates: Vec<SemanticCandidate>,
    },
}

pub(crate) enum RetainedSemanticSelection {
    NoRecord,
    Selected(SemanticSelection),
}

pub const SEMANTIC_TARGET_GUIDANCE: &str = "target semantic targets must be {app,name}; for an app observation pass the top-level app: parameter (bundle identifier, PID, or app name)";

pub enum SemanticLookup {
    Unique {
        handle: SnapshotHandle,
        resolution: Resolution,
    },
    Missing {
        target: WireElementTarget,
        reason: MissingReason,
    },
    Ambiguous {
        target: WireElementTarget,
        candidates: Vec<SemanticCandidate>,
    },
}

/// Why a semantic target found no element. The three read alike to a client — the target is
/// `missing` — but send a reader to different places: the name registry, the locator, or the
/// application's process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MissingReason {
    /// Nothing is recorded under the name.
    NoRecord,
    /// The name's locator was evaluated against a live snapshot and matched no element.
    NoCandidates { snapshot_id: crate::SnapshotId },
    /// The name was issued for an application process that is no longer the one running.
    ProcessChanged,
}

impl SemanticLookup {
    /// The JSON-RPC answer every backend gives for a lookup: the element, or a `-32002` error
    /// with `status` `missing` or `ambiguous` that names why.
    pub fn into_rpc_result(self) -> Result<(SnapshotHandle, Resolution), crate::JsonRpcError> {
        use serde_json::json;
        let (message, data) = match self {
            Self::Unique { handle, resolution } => return Ok((handle, resolution)),
            Self::Ambiguous { target, candidates } => (
                format!(
                    "semantic name is ambiguous: {} / {}",
                    target.app, target.name
                ),
                json!({"status":"ambiguous","query":target,"candidates":candidates}),
            ),
            Self::Missing {
                target,
                reason: MissingReason::NoRecord,
            } => (
                format!("semantic name not found: {} / {}", target.app, target.name),
                json!({"status":"missing","query":target}),
            ),
            Self::Missing {
                target,
                reason: MissingReason::NoCandidates { snapshot_id },
            } => (
                format!(
                    "no element matches the locator for {} / {} (0 candidates in snapshot {})",
                    target.app, target.name, snapshot_id.0
                ),
                json!({
                    "status":"missing",
                    "reason":"noCandidates",
                    "query":target,
                    "snapshotId":snapshot_id
                }),
            ),
            Self::Missing {
                target,
                reason: MissingReason::ProcessChanged,
            } => (
                format!(
                    "{} / {} was issued for an application process that is no longer the one running",
                    target.app, target.name
                ),
                json!({"status":"missing","reason":"processChanged","query":target}),
            ),
        };
        Err(crate::JsonRpcError {
            code: -32002,
            message,
            data: Some(data),
        })
    }
}

/// Whether a registration covers the process's whole observable application.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SemanticRegistrationCoverage {
    Complete,
    Partial,
}

impl SemanticRegistrationCoverage {
    /// Capture intent and native markers, before any display-only pruning is applied.
    ///
    /// Only the windows' markers count. A menu bar is always captured to a fixed depth with its
    /// submenus left for paging, so counting that bound would make every macOS registration
    /// partial, and a full look could then never retire the names of a window that has closed.
    pub fn for_capture(snapshot: &Snapshot, child_depth: Option<usize>) -> Self {
        fn truncated(node: &crate::Node) -> bool {
            node.truncation_reason.is_some() || node.children.iter().any(truncated)
        }
        if child_depth.is_some()
            || snapshot
                .app
                .windows
                .iter()
                .any(|window| truncated(&window.root))
        {
            Self::Partial
        } else {
            Self::Complete
        }
    }
}

pub const MAX_RETAINED_PARTIAL_CAPTURES_PER_PROCESS: usize = 32;
pub const DEFAULT_MAX_RETAINED_PROCESSES: usize = 8;

#[derive(Clone)]
struct NameGroup {
    records: Vec<Record>,
    /// The capture that issued these names, shared by every group one registration emitted.
    snapshot_id: Arc<crate::SnapshotId>,
    freshness: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum ProcessKey {
    Pid(crate::ProcessId),
    App(String),
}

#[derive(Clone)]
struct ProcessEntry {
    app: RecordedApp,
    // Complete evidence survives partial pressure, including refreshes of the same name.
    baseline: HashMap<String, NameGroup>,
    partial: HashMap<String, NameGroup>,
    partial_order: VecDeque<u64>,
}

#[derive(Clone)]
pub struct SemanticNameRegistry {
    max_processes: usize,
    order: VecDeque<ProcessKey>,
    processes: HashMap<ProcessKey, ProcessEntry>,
    next_freshness: u64,
}
impl Default for SemanticNameRegistry {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_RETAINED_PROCESSES)
    }
}
impl SemanticNameRegistry {
    pub fn new(max_processes: usize) -> Self {
        Self {
            max_processes: max_processes.max(1),
            order: VecDeque::new(),
            processes: HashMap::new(),
            next_freshness: 0,
        }
    }

    pub fn register(
        &mut self,
        snapshot: &Snapshot,
        coverage: SemanticRegistrationCoverage,
    ) -> Vec<SemanticElementName> {
        self.register_with_liveness(snapshot, coverage, |_| true)
    }

    pub fn register_with_liveness(
        &mut self,
        snapshot: &Snapshot,
        coverage: SemanticRegistrationCoverage,
        is_process_live: impl Fn(crate::ProcessId) -> bool,
    ) -> Vec<SemanticElementName> {
        self.register_redacted(
            snapshot,
            &crate::redact_snapshot(snapshot),
            &RedactionContext::above_each(snapshot),
            coverage,
            is_process_live,
        )
    }

    /// Registers a child page, whose names follow what a full look would withhold.
    pub fn register_page_with_liveness(
        &mut self,
        page: &ChildPage,
        is_process_live: impl Fn(crate::ProcessId) -> bool,
    ) -> Vec<SemanticElementName> {
        self.register_redacted(
            page.snapshot(),
            &page.redacted_snapshot(),
            &page.above_each(),
            SemanticRegistrationCoverage::Partial,
            is_process_live,
        )
    }

    /// `above` holds the context above each element, in the order handles are numbered in.
    fn register_redacted(
        &mut self,
        snapshot: &Snapshot,
        redacted: &Snapshot,
        above: &[Arc<RedactionContext>],
        coverage: SemanticRegistrationCoverage,
        is_process_live: impl Fn(crate::ProcessId) -> bool,
    ) -> Vec<SemanticElementName> {
        let app = RecordedApp::from(&snapshot.app);
        if let Some(replacement_pid) = app.process_id {
            let identity = app_identity(&app);
            self.processes.retain(|_, entry| {
                !entry.app.process_id.is_some_and(|pid| {
                    pid != replacement_pid
                        && app_identity(&entry.app) == identity
                        && !is_process_live(pid)
                })
            });
            self.order.retain(|key| self.processes.contains_key(key));
        }

        let names = SemanticNameDeriver::derive_redacted(redacted);
        let (mut contexts, mut shown) = (Vec::new(), Vec::new());
        for (root, title) in snapshot.app.roots() {
            walk_context(root, &[], title, &mut contexts)
        }
        for (root, title) in redacted.app.roots() {
            walk_context(root, &[], title, &mut shown)
        }
        let records: Vec<Record> = names
            .iter()
            .filter_map(|name| {
                contexts
                    .get(name.source_index)
                    .zip(shown.get(name.source_index))
                    .map(|((node, ancestors, window), shown)| {
                        // `window` is already borrowed from the observation, so nothing here
                        // copies out of the tree.
                        let mut locator = locator(node, ancestors, *window);
                        // An editable value outscores position, so a secret that moved to another
                        // field would take the name with it, and no caller could see that it had.
                        if node.editable && shown.0.value != node.value {
                            locator.value = None;
                        }
                        let quoted = quoted_record_locator(
                            &locator,
                            (node, ancestors.as_slice(), *window),
                            (shown.0, shown.1.as_slice(), shown.2),
                        );
                        Record {
                            target: WireElementTarget {
                                app: snapshot.app.name.clone(),
                                name: name.name.clone(),
                            },
                            app: RecordedApp::from(&snapshot.app),
                            candidate_label: name.candidate_label.clone(),
                            role: name.role.clone(),
                            label: name.label.clone(),
                            quoted_locator: (quoted != locator).then(|| Box::new(quoted)),
                            locator,
                            handle: snapshot.handle(name.source_index),
                            above: above[name.source_index].clone(),
                        }
                    })
            })
            .collect();
        self.next_freshness += 1;
        let freshness = self.next_freshness;
        let snapshot_id = Arc::new(snapshot.id.clone());
        let mut groups = HashMap::<String, NameGroup>::new();
        for record in records {
            groups
                .entry(record.target.name.clone())
                .or_insert_with(|| NameGroup {
                    records: Vec::new(),
                    snapshot_id: snapshot_id.clone(),
                    freshness,
                })
                .records
                .push(record);
        }
        let key = app
            .process_id
            .map_or_else(|| ProcessKey::App(app_identity(&app)), ProcessKey::Pid);
        let entry = self
            .processes
            .entry(key.clone())
            .or_insert_with(|| ProcessEntry {
                app: app.clone(),
                baseline: HashMap::new(),
                partial: HashMap::new(),
                partial_order: VecDeque::new(),
            });
        entry.app = app;
        match coverage {
            SemanticRegistrationCoverage::Complete => {
                entry.baseline = groups;
                entry.partial.clear();
                entry.partial_order.clear();
            }
            SemanticRegistrationCoverage::Partial => {
                if !groups.is_empty() {
                    entry.partial.extend(groups);
                    let referenced: HashSet<_> = entry
                        .partial
                        .values()
                        .map(|group| group.freshness)
                        .collect();
                    entry.partial_order.retain(|id| referenced.contains(id));
                    entry.partial_order.push_back(freshness);
                    while entry.partial_order.len() > MAX_RETAINED_PARTIAL_CAPTURES_PER_PROCESS {
                        if let Some(evicted) = entry.partial_order.pop_front() {
                            entry.partial.retain(|_, group| group.freshness != evicted);
                        }
                    }
                }
            }
        }
        // Process observation recency is independent of the freshness of each emitted name.
        self.order.retain(|old| old != &key);
        self.order.push_back(key);
        while self.order.len() > self.max_processes {
            if let Some(evicted) = self.order.pop_front() {
                self.processes.remove(&evicted);
            }
        }
        names
    }

    pub fn select(&self, target: &WireElementTarget) -> SemanticSelection {
        match self.select_retained(target) {
            RetainedSemanticSelection::NoRecord => SemanticSelection::Missing {
                target: target.clone(),
            },
            RetainedSemanticSelection::Selected(selection) => selection,
        }
    }

    pub fn resolve(&self, target: &WireElementTarget, live: &Snapshot) -> SemanticLookup {
        match self.select(target) {
            SemanticSelection::Selected(context) => context.resolve(live),
            SemanticSelection::Missing { target } => SemanticLookup::Missing {
                target,
                reason: MissingReason::NoRecord,
            },
            SemanticSelection::Ambiguous { target, candidates } => {
                SemanticLookup::Ambiguous { target, candidates }
            }
        }
    }

    pub(crate) fn select_retained(&self, target: &WireElementTarget) -> RetainedSemanticSelection {
        let group = self
            .processes
            .values()
            .filter_map(|entry| {
                let group = entry
                    .partial
                    .get(&target.name)
                    .or_else(|| entry.baseline.get(&target.name))?;
                group
                    .records
                    .first()
                    .filter(|record| app_matches(&target.app, &record.app))
                    .map(|_| group)
            })
            .max_by_key(|group| group.freshness);
        let Some(group) = group else {
            return RetainedSemanticSelection::NoRecord;
        };
        let latest = &group.records;
        if latest.len() > 1 {
            return RetainedSemanticSelection::Selected(SemanticSelection::Ambiguous {
                target: target.clone(),
                candidates: latest
                    .iter()
                    .map(|record| SemanticCandidate {
                        name: record.target.name.clone(),
                        candidate_label: record.candidate_label.clone(),
                        role: record.role.clone(),
                        label: record.label.clone(),
                        locator: record
                            .quoted_locator
                            .as_deref()
                            .unwrap_or(&record.locator)
                            .clone(),
                    })
                    .collect(),
            });
        }
        let record = &latest[0];
        RetainedSemanticSelection::Selected(SemanticSelection::Selected(Box::new(
            SemanticResolutionContext {
                target: target.clone(),
                locator: record.locator.clone(),
                process_id: record.app.process_id,
                recorded_snapshot_id: Some(group.snapshot_id.clone()),
                recorded_handle: Some(record.handle.clone()),
                recorded_above: Some(record.above.clone()),
                app: Some(record.app.clone()),
            },
        )))
    }
}

pub(crate) fn lookup_from_resolution(
    target: &WireElementTarget,
    result: Resolution,
    locators: Vec<Locator>,
) -> SemanticLookup {
    match result.status {
        ResolutionStatus::Unique => SemanticLookup::Unique {
            handle: result
                .best
                .as_ref()
                .expect("unique resolution has a best candidate")
                .handle
                .clone(),
            resolution: result,
        },
        ResolutionStatus::Missing => SemanticLookup::Missing {
            target: target.clone(),
            reason: MissingReason::NoCandidates {
                snapshot_id: result.snapshot_id,
            },
        },
        ResolutionStatus::Ambiguous => SemanticLookup::Ambiguous {
            target: target.clone(),
            candidates: live_candidates(target, result, locators).collect(),
        },
    }
}

/// The elements a live resolution left to choose from. `locators` are the ones
/// [`LocatorResolver::resolve_with_locators`] returned with it.
pub(crate) fn live_candidates(
    target: &WireElementTarget,
    resolution: Resolution,
    locators: Vec<Locator>,
) -> impl Iterator<Item = SemanticCandidate> {
    resolution
        .candidates
        .into_iter()
        .zip(locators)
        .map(|(candidate, locator)| SemanticCandidate {
            name: target.name.clone(),
            candidate_label: None,
            role: candidate.role,
            label: candidate.title.unwrap_or_default(),
            locator,
        })
}
fn parse_process_id(query: &str) -> Option<crate::ProcessId> {
    query.strip_prefix("pid:").unwrap_or(query).parse().ok()
}

fn app_identity(app: &RecordedApp) -> String {
    app.identifier
        .as_deref()
        .unwrap_or(&app.name)
        .to_ascii_lowercase()
}

fn app_matches(query: &str, app: &RecordedApp) -> bool {
    if let Some(pid) = parse_process_id(query) {
        return app.process_id == Some(pid);
    }
    query.eq_ignore_ascii_case(&app.name)
        || app
            .identifier
            .as_deref()
            .is_some_and(|identifier| query.eq_ignore_ascii_case(identifier))
}
fn exact(v: Option<&str>) -> Option<TextMatcher> {
    meaningful(v).map(|value| TextMatcher::Exact {
        value,
        case_sensitive: false,
    })
}
fn scope(n: &crate::Node) -> AncestorLocator {
    AncestorLocator {
        role: Some(n.role.clone()),
        subrole: n.subrole.clone(),
        identifier: exact(n.identifier.as_deref()),
        title: exact(n.title.as_deref()),
        label: exact(n.label.as_deref()),
    }
}
pub(crate) fn locator(n: &crate::Node, a: &[&crate::Node], window: Option<&str>) -> Locator {
    Locator {
        role: Some(n.role.clone()),
        subrole: n.subrole.clone(),
        title: exact(n.title.as_deref()),
        label: exact(n.label.as_deref()),
        value: exact(n.value.as_deref()),
        description: exact(n.description.as_deref()),
        identifier: exact(n.identifier.as_deref())
            .filter(|_| n.identifier.as_deref().is_some_and(|v| !generated(v))),
        actions: n.actions.clone(),
        ancestors: a.iter().rev().take(2).rev().map(|n| scope(n)).collect(),
        window: window.map(|v| AncestorLocator {
            title: exact(Some(v)),
            ..Default::default()
        }),
        nearby_text: vec![],
        frame: n.frame,
    }
}
/// A locator built by [`locator`] from `raw`, as an answer may quote it. `shown` is the same element
/// as a full look shows it.
fn quoted_record_locator(
    built: &Locator,
    raw: (&crate::Node, &[&crate::Node], Option<&str>),
    shown: (&crate::Node, &[&crate::Node], Option<&str>),
) -> Locator {
    let ancestors: Vec<Seen> = raw
        .1
        .iter()
        .zip(shown.1)
        .map(|(raw, shown)| Seen { raw, shown })
        .collect();
    let node = Seen {
        raw: raw.0,
        shown: shown.0,
    };
    let title = SeenText {
        raw: raw.2,
        shown: shown.2,
    };
    let root = ancestors.first().copied().unwrap_or(node);
    let scopes = &ancestors[ancestors.len() - built.ancestors.len()..];
    quoted_locator(built, node, scopes, Some((root, title)))
}

/// One node of an observation with the ancestry and window title a locator is built from.
///
/// Borrowed rather than owned, because a [`crate::Node`] owns its descendants: cloning one copies
/// its entire subtree. Collecting an owned node and an owned ancestor chain per node therefore
/// copied the root's whole subtree once for every element beneath it, which is quadratic in the
/// size of the tree. On a desktop shell with a couple of thousand elements that reached a gigabyte
/// before the observation had been rendered at all.
pub(crate) type NodeContext<'a> = (&'a crate::Node, Vec<&'a crate::Node>, Option<&'a str>);

pub(crate) fn walk_context<'a>(
    n: &'a crate::Node,
    a: &[&'a crate::Node],
    w: Option<&'a str>,
    out: &mut Vec<NodeContext<'a>>,
) {
    out.push((n, a.to_vec(), w));
    let mut next = a.to_vec();
    next.push(n);
    for c in &n.children {
        walk_context(c, &next, w, out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Application, Node, SnapshotId, Window};

    fn snapshot(id: &str, children: Vec<Node>) -> Snapshot {
        Snapshot {
            id: SnapshotId(id.into()),
            app: Application {
                name: "App".into(),
                process_id: None,
                identifier: Some("com.example.App".into()),
                menu_bars: Vec::new(),
                windows: vec![Window {
                    title: Some("Main".into()),
                    root: Node {
                        role: "window".into(),
                        title: Some("Main".into()),
                        children,
                        ..empty_node()
                    },
                }],
            },
        }
    }
    /// A menu bar the way AppKit exposes one: titled bar items whose one untitled menu holds the
    /// menu items.
    fn menu_bar(menus: &[(&str, &[&str])]) -> Node {
        let titled = |role: &str, title: &str, children: Vec<Node>| Node {
            role: role.into(),
            title: Some(title.into()),
            children,
            ..empty_node()
        };
        Node {
            role: "AXMenuBar".into(),
            children: menus
                .iter()
                .map(|(bar_item, items)| {
                    let menu = Node {
                        role: "AXMenu".into(),
                        children: items
                            .iter()
                            .map(|item| titled("AXMenuItem", item, vec![]))
                            .collect(),
                        ..empty_node()
                    };
                    titled("AXMenuBarItem", bar_item, vec![menu])
                })
                .collect(),
            ..empty_node()
        }
    }

    #[test]
    fn menu_bar_items_are_named_under_menu_beside_unchanged_window_names() {
        let windowed = snapshot("menus", vec![button("Copy", None)]);
        let before = SemanticNameDeriver::derive(&windowed);
        let mut with_menus = windowed.clone();
        with_menus.app.menu_bars = vec![menu_bar(&[
            ("Apple", &["About This Mac"]),
            ("Edit", &["Undo", "Copy"]),
        ])];
        let after = SemanticNameDeriver::derive(&with_menus);

        // The window's names come first and are untouched by the menu bar after them.
        assert_eq!(after[..before.len()], before[..]);
        let menu_names: Vec<_> = after[before.len()..]
            .iter()
            .map(|name| name.name.as_str())
            .collect();
        assert_eq!(
            menu_names,
            [
                "menu/apple",
                "menu/apple/about-this-mac",
                "menu/edit",
                "menu/edit/undo",
                "menu/edit/copy",
            ]
        );
        // Source indices count through the menu bar the way capture handles do.
        let copy = after.iter().find(|n| n.name == "menu/edit/copy").unwrap();
        let node = with_menus.node(copy.source_index).unwrap();
        assert_eq!(
            (node.role.as_str(), node.title.as_deref()),
            ("AXMenuItem", Some("Copy"))
        );

        // A window-less application names its menu bar the same way.
        let mut windowless = with_menus.clone();
        windowless.app.windows.clear();
        let names: Vec<_> = SemanticNameDeriver::derive(&windowless)
            .into_iter()
            .map(|name| name.name)
            .collect();
        assert_eq!(names, menu_names);
    }

    /// A status-item bar the way AppKit exposes one: an `AXMenuBar` whose `AXMenuExtra` items each
    /// hold one untitled menu. Each status item is labelled only by its help text, if at all.
    fn status_bar(items: &[(Option<&str>, &[&str])]) -> Node {
        let mut bar = menu_bar(
            &items
                .iter()
                .map(|(_, menu)| ("", *menu))
                .collect::<Vec<_>>(),
        );
        for (item, (help, _)) in bar.children.iter_mut().zip(items) {
            item.title = None;
            item.subrole = Some("AXMenuExtra".into());
            item.description = help.map(str::to_owned);
        }
        bar
    }

    fn names_of(snapshot: &Snapshot) -> Vec<String> {
        SemanticNameDeriver::derive(snapshot)
            .into_iter()
            .map(|name| name.name)
            .collect()
    }

    #[test]
    fn status_items_are_named_under_status_apart_from_the_application_menu() {
        let mut app = snapshot("status", vec![]);
        app.app.name = "Stream Deck".into();
        app.app.windows.clear();
        app.app.menu_bars = vec![menu_bar(&[("Stream Deck", &["Preferences…"])])];
        let app_menu_only = SemanticNameDeriver::derive(&app);
        app.app.menu_bars.push(status_bar(&[(
            Some("Stream Deck"),
            &["Preferences…", "Profile 2"],
        )]));
        let names = SemanticNameDeriver::derive(&app);

        // The application menu's names are exactly what they were without the status bar.
        assert_eq!(names[..app_menu_only.len()], app_menu_only[..]);
        let status: Vec<_> = names[app_menu_only.len()..]
            .iter()
            .map(|name| (name.name.as_str(), name.collision_free))
            .collect();
        assert_eq!(
            status,
            [
                ("status/stream-deck", true),
                ("status/stream-deck/preferences", true),
                ("status/stream-deck/profile-2", true),
            ]
        );
        assert!(
            names
                .iter()
                .any(|name| name.name == "menu/stream-deck/preferences" && name.collision_free)
        );
    }

    #[test]
    fn an_unlabelled_status_item_takes_its_application_s_name() {
        let mut app = snapshot("status", vec![]);
        app.app.name = "Amphetamine".into();
        app.app.windows.clear();
        app.app.menu_bars = vec![status_bar(&[(None, &["Indefinitely"])])];
        assert_eq!(
            names_of(&app),
            ["status/amphetamine", "status/amphetamine/indefinitely"]
        );

        // Two unlabelled status items of one application both fall back to its name, and the
        // collision is reported rather than resolved to either of them.
        app.app.menu_bars = vec![status_bar(&[
            (None, &["Indefinitely"]),
            (None, &["Indefinitely"]),
        ])];
        let names = SemanticNameDeriver::derive(&app);
        let items: Vec<_> = names
            .iter()
            .map(|name| {
                (
                    name.name.as_str(),
                    name.resolution.clone(),
                    name.candidate_label.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            items,
            [
                (
                    "status/amphetamine",
                    SemanticNameResolution::Ambiguous,
                    Some("status/amphetamine-1")
                ),
                (
                    "status/amphetamine/indefinitely",
                    SemanticNameResolution::Ambiguous,
                    Some("status/amphetamine/indefinitely-1")
                ),
                (
                    "status/amphetamine",
                    SemanticNameResolution::Ambiguous,
                    Some("status/amphetamine-2")
                ),
                (
                    "status/amphetamine/indefinitely",
                    SemanticNameResolution::Ambiguous,
                    Some("status/amphetamine/indefinitely-2")
                ),
            ]
        );
    }

    #[test]
    fn a_status_item_called_status_keeps_its_own_segment() {
        let mut app = snapshot("status", vec![]);
        app.app.name = "Status".into();
        app.app.windows.clear();
        app.app.menu_bars = vec![menu_bar(&[("Status", &["Preferences…"])])];
        let app_menu = names_of(&app);
        assert_eq!(app_menu, ["menu/status", "menu/status/preferences"]);
        app.app
            .menu_bars
            .push(status_bar(&[(None, &["Preferences…"])]));
        assert_eq!(
            names_of(&app),
            [
                "menu/status",
                "menu/status/preferences",
                "status/status",
                "status/status/preferences",
            ]
        );
    }

    #[test]
    fn a_paged_status_item_names_its_items_relative_to_itself() {
        let bar = status_bar(&[(Some("Axon"), &["Quit Axon Menu"])]);
        let mut page = snapshot("page", vec![]);
        page.app.windows[0].root = bar.children[0].clone();
        assert_eq!(names_of(&page), ["axon", "axon/quit-axon-menu"]);
    }

    fn empty_node() -> Node {
        Node {
            role: String::new(),
            subrole: None,
            name: None,
            title: None,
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
        }
    }
    fn button(title: &str, id: Option<&str>) -> Node {
        Node {
            role: "button".into(),
            title: Some(title.into()),
            identifier: id.map(str::to_owned),
            actions: vec!["invoke".into()],
            ..empty_node()
        }
    }

    fn text(role: &str, value: &str) -> Node {
        Node {
            role: role.into(),
            value: Some(value.into()),
            ..empty_node()
        }
    }
    fn described(description: &str, node: Node) -> Node {
        Node {
            description: Some(description.into()),
            ..node
        }
    }
    fn group(description: Option<&str>, children: Vec<Node>) -> Node {
        Node {
            role: "group".into(),
            description: description.map(str::to_owned),
            children,
            ..empty_node()
        }
    }
    /// Asserts the names of everything under the window, and that `secrets` appear nowhere in
    /// what a look of the snapshot answers or in what the deriver returns.
    fn assert_names(children: Vec<Node>, expected: &[&str], secrets: &[&str]) {
        let observed = snapshot("withheld", children);
        let names = SemanticNameDeriver::derive(&observed);
        let actual: Vec<_> = names[1..].iter().map(|name| name.name.as_str()).collect();
        assert_eq!(actual, expected);
        let look = crate::redact_snapshot(&render_semantic_names(&observed, &names));
        let printed = format!("{look:?}{names:?}").to_lowercase();
        for secret in secrets {
            let slug = semantic_slug(secret, 64).unwrap();
            assert!(!printed.contains(&secret.to_lowercase()), "{secret}");
            assert!(!printed.contains(&slug), "{slug}");
        }
    }

    #[test]
    fn withheld_values_never_name_an_element() {
        // By label, by role, by pattern, and by what an ancestor is called.
        assert_names(
            vec![described("API key", text("AXTextField", "hunter2"))],
            &["main/api-key"],
            &["hunter2"],
        );
        assert_names(
            vec![text("AXSecureTextField", "swordfish")],
            &["main/axsecuretextfield"],
            &["swordfish"],
        );
        assert_names(
            vec![described("Contact", text("AXTextField", "ada@example.com"))],
            &["main/contact"],
            &["ada@example.com"],
        );
        assert_names(
            vec![group(
                Some("Recovery code"),
                vec![text("AXStaticText", "alpha bravo")],
            )],
            &["main/recovery-code/axstatictext"],
            &["alpha bravo"],
        );
    }

    #[test]
    fn a_password_field_is_named_by_its_label_or_else_its_role() {
        for (role, subrole, unlabelled) in [
            ("AXTextField", "AXSecureTextField", "main/axtextfield"),
            ("Edit", crate::UIA_PASSWORD_SUBROLE, "main/edit"),
            ("text box", crate::ATSPI_PASSWORD_SUBROLE, "main/text-box"),
        ] {
            for secret in ["swordfish", "marlin"] {
                let password = Node {
                    subrole: Some(subrole.into()),
                    ..text(role, secret)
                };
                let labelled = Node {
                    label: Some("Entry".into()),
                    ..password.clone()
                };
                assert_names(vec![password], &[unlabelled], &[secret]);
                assert_names(vec![labelled], &["main/entry"], &[secret]);
            }
        }
    }

    #[test]
    fn withheld_titles_labels_descriptions_and_identifiers_never_name_an_element() {
        let email = "ada@example.com";
        let labelled = Node {
            label: Some(email.into()),
            ..button("", Some("account"))
        };
        assert_names(
            vec![
                button(email, None),
                labelled,
                described(email, text("AXImage", "")),
                Node {
                    role: "AXLink".into(),
                    identifier: Some(email.into()),
                    ..empty_node()
                },
            ],
            &["main/button", "main/account", "main/aximage", "main/axlink"],
            &[email],
        );
        // An identifier told these apart, and one of the two is withheld.
        assert_names(
            vec![button("Save", Some(email)), button("Save", Some("other"))],
            &["main/save", "main/save-other"],
            &[email],
        );
        assert_names(
            vec![button("Save", Some(email)), button("Save", None)],
            &["main/save-button", "main/save"],
            &[email],
        );
    }

    #[test]
    fn no_name_depends_on_what_withheld_text_says() {
        let section = |children: Vec<Node>, secret: Option<&str>| Node {
            children,
            ..match secret {
                Some(secret) => text("AXSecureTextField", secret),
                None => button("Account", None),
            }
        };
        // The same path of three shown segments under a withheld element and under a shown one, so
        // that only the segment above the path can tell the two apart.
        let path = || {
            vec![Node {
                children: vec![Node {
                    children: vec![button("Save", None)],
                    ..button("Format", None)
                }],
                ..button("Tools", None)
            }]
        };
        let names = |secret: &str| {
            let observed = snapshot(
                "secret",
                vec![
                    button("Save", None),
                    text("AXSecureTextField", secret),
                    section(path(), Some(secret)),
                    section(path(), None),
                    button("Share", Some(&format!("{secret} ada@example.com"))),
                    button("Share", Some("other-ada-example-com")),
                    button("Share", None),
                    button("Copy", None),
                    described("Copy", text("AXSecureTextField", secret)),
                ],
            );
            SemanticNameDeriver::derive(&observed)
        };
        let expected = names("hunter2");
        let printed: Vec<_> = expected.iter().map(|name| name.name.as_str()).collect();
        assert_eq!(
            printed,
            [
                "main",
                "main/save",
                "main/axsecuretextfield-1",
                "main/axsecuretextfield-2",
                "main/axsecuretextfield/tools",
                "axsecuretextfield/tools/format",
                "tools/format/save",
                "main/account",
                "main/account/tools",
                "account/tools/format",
                "account/tools/format/save",
                "main/share-button",
                "main/share-other-ada-example-com",
                "main/share",
                "main/copy",
                "main/copy-AXSecureTextField",
            ]
        );
        for secret in [
            "Save",
            "Account",
            "Main",
            "AXSecureTextField",
            "other",
            "Copy",
            " ",
            "\u{2022}\u{2022}\u{2022}",
        ] {
            assert_eq!(names(secret), expected, "{secret}");
        }
    }

    #[test]
    fn withheld_text_outside_a_name_leaves_that_name_alone() {
        let mut titled = snapshot(
            "titled",
            vec![Node {
                role: "toolbar".into(),
                title: Some("Tools".into()),
                children: vec![Node {
                    role: "group".into(),
                    title: Some("Format".into()),
                    children: vec![button("Bold", None), button("Bold", None)],
                    ..empty_node()
                }],
                ..empty_node()
            }],
        );
        titled.app.windows[0].title = Some("ada@example.com".into());
        titled.app.windows[0].root.title = Some("ada@example.com".into());
        let names = SemanticNameDeriver::derive(&titled);
        let actual: Vec<_> = names
            .iter()
            .map(|name| (name.name.as_str(), name.collision_free))
            .collect();
        assert_eq!(
            actual,
            [
                ("window", true),
                ("window/tools", true),
                ("tools/format/bold", false),
                ("tools/format/bold", false),
            ]
        );
    }

    #[test]
    fn elements_beneath_withheld_text_do_not_repeat_it() {
        let field = |value: &str| Node {
            children: vec![button("Clear", None)],
            ..text("AXSecureTextField", value)
        };
        assert_names(
            vec![field("swordfish"), field("hunter2")],
            &[
                "main/axsecuretextfield-1",
                "main/axsecuretextfield/clear-1",
                "main/axsecuretextfield-2",
                "main/axsecuretextfield/clear-2",
            ],
            &["swordfish", "hunter2"],
        );
    }

    #[test]
    fn names_built_from_shown_text_are_unchanged_beside_withheld_text() {
        let ordinary = || {
            vec![
                Node {
                    role: "group".into(),
                    identifier: Some("StandardInputView".into()),
                    children: vec![text("AXStaticText", "\u{200e}46")],
                    ..empty_node()
                },
                Node {
                    title: Some("API key".into()),
                    ..text("AXStaticText", "")
                },
                Node {
                    title: Some("Password".into()),
                    ..text("AXSecureTextField", "swordfish")
                },
                button("Share", None),
                button("Share", None),
            ]
        };
        let expected = [
            "main/standardinputview/46",
            "main/api-key",
            "main/password",
            "main/share",
            "main/share",
        ];
        assert_names(ordinary(), &expected, &["swordfish"]);

        let mut children = ordinary();
        children.push(described("API key", text("AXTextField", "hunter2")));
        children.push(described("Share", text("button", "ada@example.com")));
        let mut beside = expected.to_vec();
        beside.extend(["main/api-key-AXTextField", "main/share-button"]);
        assert_names(
            children.clone(),
            &beside,
            &["swordfish", "hunter2", "ada@example.com"],
        );
        let names = SemanticNameDeriver::derive(&snapshot("beside", children));
        assert_eq!(
            names
                .iter()
                .map(|name| name.collision_free)
                .collect::<Vec<_>>(),
            [true, true, true, true, false, false, true, true]
        );
    }

    #[test]
    fn names_issued_for_withheld_text_resolve_against_a_fresh_capture() {
        let field = |value: &str, y: f64| Node {
            editable: true,
            frame: Some(crate::Rect {
                x: 0.0,
                y,
                width: 100.0,
                height: 20.0,
            }),
            ..text("AXSecureTextField", value)
        };
        let capture = |id: &str, first: &str, second: &str| {
            snapshot(
                id,
                vec![
                    field(first, 0.0),
                    field(second, 40.0),
                    described("API key", field(first, 80.0)),
                    button("ada@example.com", None),
                ],
            )
        };
        let mut registry = SemanticNameRegistry::default();
        let names = registry.register(
            &capture("old", "swordfish", "hunter2"),
            SemanticRegistrationCoverage::Complete,
        );
        assert_eq!(names.len(), 5);
        for live in [
            capture("same", "swordfish", "hunter2"),
            capture("retyped", "correct horse", "battery staple"),
            capture("swapped", "hunter2", "swordfish"),
        ] {
            for name in &names[1..] {
                match registry.resolve(&target("App", name.name.clone()), &live) {
                    SemanticLookup::Unique { handle, .. } => {
                        assert_eq!(handle, live.handle(name.source_index), "{}", name.name)
                    }
                    _ => panic!("{} did not resolve", name.name),
                }
            }
        }
    }

    #[test]
    fn resolution_answers_quote_only_text_a_full_look_shows() {
        const CARD: &str = "4111 1111 1111 1111";
        const PHONE: &str = "415-555-2671";
        let secrets = [
            "alpha bravo",
            CARD,
            PHONE,
            "ada@example.com",
            "bob@example.com",
        ];
        let assert_withheld = |answer: String| {
            for secret in secrets {
                assert!(!answer.contains(secret), "{secret} in {answer}");
            }
        };
        let mut observed = snapshot(
            "observed",
            vec![group(
                Some("Recovery code"),
                vec![Node {
                    title: Some(CARD.into()),
                    label: Some("ada@example.com".into()),
                    children: vec![
                        text("AXStaticText", "alpha bravo"),
                        Node {
                            label: Some("ada@example.com".into()),
                            description: Some("bob@example.com".into()),
                            identifier: Some(PHONE.into()),
                            ..button(CARD, None)
                        },
                    ],
                    ..group(None, vec![])
                }],
            )],
        );
        observed.app.windows[0].title = Some(PHONE.into());
        let mut registry = SemanticNameRegistry::default();
        let names = registry.register(&observed, SemanticRegistrationCoverage::Complete);
        assert_eq!(names.len(), 3, "the window, the code and the button");
        for name in &names[1..] {
            let target = target("App", name.name.clone());
            let (handle, resolution) = registry
                .resolve(&target, &observed)
                .into_rpc_result()
                .unwrap_or_else(|error| panic!("{}: {error:?}", name.name));
            assert_eq!(handle, observed.handle(name.source_index));
            assert_withheld(serde_json::to_string(&resolution).unwrap());
        }

        // The reasons still say which texts matched.
        let button = target("App", names[2].name.clone());
        let (_, resolution) = registry
            .resolve(&button, &observed)
            .into_rpc_result()
            .unwrap();
        let best = resolution.best.unwrap();
        assert_eq!(best.title.as_deref(), Some("<redacted: financial-data>"));
        for reason in [
            "title exact <redacted: financial-data>",
            "label exact <redacted: pii-identifier>",
            "description exact <redacted: pii-identifier>",
            "window title exact <redacted: pii-identifier>",
            "ancestor title exact <redacted: financial-data>",
        ] {
            assert!(
                best.reasons.iter().any(|r| r == reason),
                "{:?}",
                best.reasons
            );
        }

        // Two live elements now fit the name.
        let mut doubled = observed.clone();
        let list = &mut doubled.app.windows[0].root.children[0].children[0].children;
        list.extend(list.clone());
        for index in [1, 2] {
            let target = target("App", names[index].name.clone());
            let error = registry
                .resolve(&target, &doubled)
                .into_rpc_result()
                .unwrap_err();
            let data = error.data.unwrap();
            assert_eq!(data["status"], "ambiguous");
            assert_eq!(data["candidates"].as_array().unwrap().len(), 2);
            assert_withheld(data.to_string());
        }
    }

    #[test]
    fn resolution_answers_withhold_roles_and_actions_an_application_wrote() {
        // AT-SPI hands over role and action names as the application spells them.
        let odd = |node: Node| Node {
            role: "ada@example.com".into(),
            subrole: Some("bob@example.com".into()),
            actions: vec!["carol@example.com".into(), "click".into()],
            ..node
        };
        let share = odd(button("Share", None));
        let observed = snapshot(
            "odd",
            vec![
                odd(group(None, vec![odd(button("Save", None))])),
                share.clone(),
                share,
            ],
        );
        let names = SemanticNameDeriver::derive(&observed);
        let mut registry = SemanticNameRegistry::default();
        registry.register(&observed, SemanticRegistrationCoverage::Complete);
        let mut doubled = observed.clone();
        let children = &mut doubled.app.windows[0].root.children[0].children;
        children.extend(children.clone());
        let resolve = |label: &str, live: &Snapshot| {
            let name = names.iter().find(|name| name.label == label).unwrap();
            registry
                .resolve(&target("App", name.name.clone()), live)
                .into_rpc_result()
        };

        let (_, resolution) = resolve("Save", &observed).unwrap();
        let best = resolution.best.as_ref().unwrap();
        for reason in [
            "role <redacted: pii-identifier>",
            "subrole <redacted: pii-identifier>",
            "action <redacted: pii-identifier>",
            "action click",
            "ancestor role <redacted: pii-identifier>",
        ] {
            assert!(
                best.reasons.iter().any(|r| r == reason),
                "{:?}",
                best.reasons
            );
        }
        let recorded = resolve("Share", &observed).unwrap_err().data.unwrap();
        let live = resolve("Save", &doubled).unwrap_err().data.unwrap();
        for answer in [
            serde_json::to_string(&resolution).unwrap(),
            recorded.to_string(),
            live.to_string(),
        ] {
            assert!(!answer.contains("example.com"), "{answer}");
        }
        for ambiguous in [recorded, live] {
            assert_eq!(ambiguous["candidates"].as_array().unwrap().len(), 2);
        }
    }

    #[test]
    fn candidates_recorded_under_one_name_quote_only_shown_text() {
        let share = |value: &str| Node {
            value: Some(value.into()),
            ..button("Share", None)
        };
        let mut observed = snapshot(
            "shared",
            vec![share("ada@example.com"), share("bob@example.com")],
        );
        observed.app.windows[0].title = Some("carol@example.com".into());
        let mut registry = SemanticNameRegistry::default();
        let names = registry.register(&observed, SemanticRegistrationCoverage::Complete);
        let shared = &names[1];
        assert_eq!(shared.name, names[2].name);
        let error = registry
            .resolve(&target("App", shared.name.clone()), &observed)
            .into_rpc_result()
            .unwrap_err();
        let data = error.data.unwrap();
        assert_eq!(
            data["candidates"][0]["locator"]["value"]["exact"],
            "<redacted: pii-identifier>"
        );
        assert!(!data.to_string().contains("example.com"), "{data}");
    }

    fn hierarchical_capture(id: &str) -> Snapshot {
        with_pid(
            snapshot(
                id,
                vec![Node {
                    role: "group".into(),
                    title: Some("Editor".into()),
                    children: vec![button("Save", Some("save"))],
                    ..empty_node()
                }],
            ),
            41,
        )
    }

    fn assert_retained_descendant_after(mut partial: Snapshot) {
        let mut registry = SemanticNameRegistry::default();
        let original = hierarchical_capture("original");
        let name = registry
            .register(&original, SemanticRegistrationCoverage::Complete)
            .into_iter()
            .find(|name| name.label == "Save")
            .unwrap()
            .name;
        let target = target("pid:41", name);
        let SemanticSelection::Selected(before) = registry.select(&target) else {
            panic!("original evidence missing");
        };
        partial.app.process_id = Some(41);
        registry.register(&partial, SemanticRegistrationCoverage::Partial);
        let SemanticSelection::Selected(after) = registry.select(&target) else {
            panic!("partial observation revoked uncovered descendant");
        };
        assert_eq!(after.process_id(), Some(41));
        assert_eq!(after.locator(), before.locator());
        assert_eq!(after.recorded_handle(), before.recorded_handle());
        assert_eq!(after.recorded_snapshot_id.as_deref(), Some(&original.id));
        assert!(Arc::ptr_eq(
            after.recorded_snapshot_id.as_ref().unwrap(),
            before.recorded_snapshot_id.as_ref().unwrap()
        ));
        let fresh = hierarchical_capture("fresh");
        match after.resolve(&fresh) {
            SemanticLookup::Unique { handle, .. } => assert_eq!(handle, fresh.handle(2)),
            _ => panic!("retained descendant did not resolve against fresh evidence"),
        }
    }

    #[test]
    fn partial_root_only_retains_original_descendant() {
        assert_retained_descendant_after(snapshot("root-only", vec![]));
    }

    #[test]
    fn partial_empty_leaf_page_retains_original_hierarchical_name() {
        let mut page = snapshot("leaf-page", vec![]);
        page.app.windows[0].root = button("Save", Some("save"));
        assert!(page.app.windows[0].root.children.is_empty());
        assert_retained_descendant_after(page);
    }

    #[test]
    fn registry_resolves_recorded_facts_against_a_fresh_capture() {
        let mut registry = SemanticNameRegistry::default();
        let observed = snapshot("old", vec![button("Save", Some("save"))]);
        let name = registry
            .register(&observed, SemanticRegistrationCoverage::Complete)
            .into_iter()
            .find(|n| n.label == "Save")
            .unwrap()
            .name;
        let live = snapshot(
            "new",
            vec![button("Other", None), button("Save", Some("save"))],
        );
        match registry.resolve(
            &WireElementTarget {
                app: "com.example.App".into(),
                name,
            },
            &live,
        ) {
            SemanticLookup::Unique { handle, .. } => assert_eq!(handle, live.handle(2)),
            _ => panic!("recorded name did not resolve live"),
        }
    }

    #[test]
    fn ambiguous_names_return_handle_free_candidate_summaries() {
        let mut registry = SemanticNameRegistry::default();
        let observed = snapshot("old", vec![button("Share", None), button("Share", None)]);
        let name = registry
            .register(&observed, SemanticRegistrationCoverage::Complete)
            .into_iter()
            .find(|n| n.label == "Share")
            .unwrap()
            .name;
        match registry.resolve(
            &WireElementTarget {
                app: "App".into(),
                name,
            },
            &observed,
        ) {
            SemanticLookup::Ambiguous { candidates, .. } => {
                assert_eq!(candidates.len(), 2);
                let json = serde_json::to_string(&candidates).unwrap();
                assert!(!json.contains("handle"));
            }
            _ => panic!("duplicate name was not ambiguous"),
        }
    }

    #[test]
    fn registry_never_uses_a_newer_record_from_another_application() {
        let mut registry = SemanticNameRegistry::default();
        let mut app_a = snapshot("a-old", vec![button("Save", Some("a-save"))]);
        app_a.app.name = "App A".into();
        app_a.app.identifier = Some("com.example.a".into());
        let name = registry
            .register(&app_a, SemanticRegistrationCoverage::Complete)
            .into_iter()
            .find(|name| name.label == "Save")
            .unwrap()
            .name;

        let mut app_b = snapshot("b-new", vec![button("Save", Some("b-save"))]);
        app_b.app.name = "App B".into();
        app_b.app.identifier = Some("com.example.b".into());
        registry.register(&app_b, SemanticRegistrationCoverage::Complete);

        let mut live_a = snapshot("a-live", vec![button("Save", Some("a-save"))]);
        live_a.app = app_a.app.clone();
        match registry.resolve(
            &WireElementTarget {
                app: "com.example.a".into(),
                name,
            },
            &live_a,
        ) {
            SemanticLookup::Unique { handle, .. } => assert_eq!(handle, live_a.handle(1)),
            _ => panic!("App B's newer record shadowed App A's semantic name"),
        }
    }
    fn with_pid(mut snapshot: Snapshot, pid: crate::ProcessId) -> Snapshot {
        snapshot.app.process_id = Some(pid);
        snapshot
    }

    fn target(app: &str, name: String) -> WireElementTarget {
        WireElementTarget {
            app: app.into(),
            name,
        }
    }

    #[test]
    fn pid_aliases_select_the_exact_process() {
        let mut registry = SemanticNameRegistry::default();
        let one = with_pid(snapshot("one", vec![button("Save", Some("one"))]), 41);
        let name = registry
            .register(&one, SemanticRegistrationCoverage::Complete)
            .into_iter()
            .find(|n| n.label == "Save")
            .unwrap()
            .name;
        let two = with_pid(snapshot("two", vec![button("Save", Some("two"))]), 42);
        registry.register(&two, SemanticRegistrationCoverage::Complete);

        for alias in ["41", "pid:41"] {
            let SemanticSelection::Selected(context) =
                registry.select(&target(alias, name.clone()))
            else {
                panic!("PID alias did not select evidence");
            };
            assert_eq!(context.process_id(), Some(41));
        }
    }

    #[test]
    fn live_same_identity_processes_coexist_and_name_uses_newest_process() {
        let mut registry = SemanticNameRegistry::default();
        let old = with_pid(snapshot("old", vec![button("Save", Some("old"))]), 41);
        let name = registry
            .register_with_liveness(&old, SemanticRegistrationCoverage::Complete, |_| true)
            .into_iter()
            .find(|n| n.label == "Save")
            .unwrap()
            .name;
        let new = with_pid(snapshot("new", vec![button("Save", Some("new"))]), 42);
        registry.register_with_liveness(&new, SemanticRegistrationCoverage::Complete, |pid| {
            pid == 41
        });

        let SemanticSelection::Selected(by_name) = registry.select(&target("App", name.clone()))
        else {
            panic!("name did not select newest process");
        };
        assert_eq!(by_name.process_id(), Some(42));
        let SemanticSelection::Selected(by_pid) = registry.select(&target("41", name)) else {
            panic!("old live process was discarded");
        };
        assert_eq!(by_pid.process_id(), Some(41));
    }

    #[test]
    fn frequent_recaptures_do_not_evict_a_live_sibling_process() {
        let mut registry = SemanticNameRegistry::new(3);
        let sibling = with_pid(
            snapshot("sibling", vec![button("Save", Some("sibling"))]),
            41,
        );
        let name = registry
            .register_with_liveness(&sibling, SemanticRegistrationCoverage::Complete, |_| true)
            .into_iter()
            .find(|n| n.label == "Save")
            .unwrap()
            .name;

        for index in 0..10 {
            let current = with_pid(
                snapshot(
                    &format!("current-{index}"),
                    vec![button("Save", Some("current"))],
                ),
                42,
            );
            registry.register_with_liveness(
                &current,
                SemanticRegistrationCoverage::Complete,
                |_| true,
            );
        }

        let SemanticSelection::Selected(context) = registry.select(&target("41", name)) else {
            panic!("recapturing one live process evicted its live sibling");
        };
        assert_eq!(context.process_id(), Some(41));
    }

    #[test]
    fn replacement_removes_only_proven_dead_same_identity_process() {
        let mut registry = SemanticNameRegistry::default();
        let old = with_pid(snapshot("old", vec![button("Save", Some("old"))]), 41);
        let name = registry
            .register(&old, SemanticRegistrationCoverage::Complete)
            .into_iter()
            .find(|n| n.label == "Save")
            .unwrap()
            .name;
        let mut unrelated = with_pid(snapshot("other", vec![button("Save", Some("other"))]), 99);
        unrelated.app.name = "Other".into();
        unrelated.app.identifier = Some("com.example.other".into());
        let other_name = registry
            .register(&unrelated, SemanticRegistrationCoverage::Complete)
            .into_iter()
            .find(|n| n.label == "Save")
            .unwrap()
            .name;
        let replacement = with_pid(
            snapshot("replacement", vec![button("Save", Some("new"))]),
            42,
        );
        registry.register_with_liveness(
            &replacement,
            SemanticRegistrationCoverage::Complete,
            |_| false,
        );

        assert!(matches!(
            registry.select(&target("41", name)),
            SemanticSelection::Missing { .. }
        ));
        assert!(matches!(
            registry.select(&target("99", other_name)),
            SemanticSelection::Selected(_)
        ));
    }

    #[test]
    fn selected_process_refuses_a_different_live_snapshot() {
        let mut registry = SemanticNameRegistry::default();
        let observed = with_pid(snapshot("old", vec![button("Save", Some("save"))]), 41);
        let name = registry
            .register(&observed, SemanticRegistrationCoverage::Complete)
            .into_iter()
            .find(|n| n.label == "Save")
            .unwrap()
            .name;
        let SemanticSelection::Selected(context) = registry.select(&target("41", name)) else {
            panic!("record was not selected");
        };
        let wrong = with_pid(snapshot("wrong", vec![button("Save", Some("save"))]), 42);
        assert!(matches!(
            context.resolve(&wrong),
            SemanticLookup::Missing {
                reason: MissingReason::ProcessChanged,
                ..
            }
        ));
        let error = context.resolve(&wrong).into_rpc_result().unwrap_err();
        assert_eq!(error.code, -32002);
        assert!(
            error.message.ends_with(
                "was issued for an application process that is no longer the one running"
            ),
            "{}",
            error.message
        );
        assert_eq!(error.data.unwrap()["reason"], "processChanged");

        let unknown = snapshot("unknown", vec![button("Save", Some("save"))]);
        assert!(matches!(
            context.resolve(&unknown),
            SemanticLookup::Missing {
                reason: MissingReason::ProcessChanged,
                ..
            }
        ));
    }

    /// A locator that matches nothing and a name that was never issued are different failures,
    /// and the error must send the reader to the right one.
    #[test]
    fn a_missing_lookup_names_why_it_found_nothing() {
        let live = snapshot("live", vec![button("Save", Some("save"))]);
        let mut registry = SemanticNameRegistry::default();
        let gone = issued(
            &mut registry,
            &snapshot("before", vec![button("Gone", Some("absent"))]),
            SemanticRegistrationCoverage::Complete,
            "Gone",
        );
        let query = target("App", gone.clone());

        let error = registry
            .resolve(&query, &live)
            .into_rpc_result()
            .unwrap_err();
        assert_eq!(error.code, -32002);
        assert_eq!(
            error.message,
            format!(
                "no element matches the locator for App / {gone} (0 candidates in snapshot live)"
            )
        );
        assert_eq!(
            error.data,
            Some(serde_json::json!({
                "status": "missing",
                "reason": "noCandidates",
                "query": {"app": "App", "name": gone},
                "snapshotId": "live"
            }))
        );

        let never_issued = WireElementTarget {
            app: "App".into(),
            name: "never-issued".into(),
        };
        let error = registry
            .resolve(&never_issued, &live)
            .into_rpc_result()
            .unwrap_err();
        assert_eq!(error.message, "semantic name not found: App / never-issued");
        assert_eq!(
            error.data,
            Some(serde_json::json!({
                "status": "missing",
                "query": {"app": "App", "name": "never-issued"}
            }))
        );
    }

    fn issued(
        registry: &mut SemanticNameRegistry,
        snapshot: &Snapshot,
        coverage: SemanticRegistrationCoverage,
        label: &str,
    ) -> String {
        registry
            .register(snapshot, coverage)
            .into_iter()
            .find(|name| name.label == label)
            .unwrap()
            .name
    }

    fn selected(
        registry: &SemanticNameRegistry,
        app: &str,
        name: &str,
    ) -> Box<SemanticResolutionContext> {
        let SemanticSelection::Selected(context) = registry.select(&target(app, name.into()))
        else {
            panic!("expected unique {app}/{name}");
        };
        context
    }

    fn missing(registry: &SemanticNameRegistry, app: &str, name: &str) {
        assert!(
            matches!(
                registry.select(&target(app, name.into())),
                SemanticSelection::Missing { .. }
            ),
            "expected missing {app}/{name}"
        );
    }

    fn empty_capture(id: &str, pid: crate::ProcessId) -> Snapshot {
        let mut capture = with_pid(snapshot(id, vec![]), pid);
        capture.app.windows.clear();
        capture
    }

    #[test]
    fn coverage_uses_capture_intent_and_recursive_native_markers() {
        let mut capture = hierarchical_capture("coverage");
        // A menu bar's submenus are left for paging by design, which is not a partial capture.
        let mut bar = menu_bar(&[("File", &["Open Recent"])]);
        bar.children[0].children[0].children[0].truncation_reason =
            Some("depth limit reached".into());
        capture.app.menu_bars = vec![bar];
        assert_eq!(
            SemanticRegistrationCoverage::for_capture(&capture, None),
            SemanticRegistrationCoverage::Complete
        );
        for bound in [0, 1, 100] {
            assert_eq!(
                SemanticRegistrationCoverage::for_capture(&capture, Some(bound)),
                SemanticRegistrationCoverage::Partial
            );
        }
        capture.app.windows[0].root.children[0].children[0].truncation_reason =
            Some("native limit".into());
        assert_eq!(
            SemanticRegistrationCoverage::for_capture(&capture, None),
            SemanticRegistrationCoverage::Partial
        );
    }

    #[test]
    fn complete_value_name_churn_replaces_provenance_and_revokes_omitted_names() {
        let mut registry = SemanticNameRegistry::default();
        let mut previous: Option<(String, std::sync::Weak<crate::SnapshotId>)> = None;
        for index in 0..64 {
            let value = format!("Value {index}");
            let capture = with_pid(
                snapshot(
                    &format!("complete-{index}"),
                    vec![Node {
                        role: "text".into(),
                        value: Some(value.clone()),
                        editable: true,
                        ..empty_node()
                    }],
                ),
                41,
            );
            let name = issued(
                &mut registry,
                &capture,
                SemanticRegistrationCoverage::Complete,
                &value,
            );
            if let Some((old_name, old_provenance)) = previous.take() {
                missing(&registry, "41", &old_name);
                assert!(old_provenance.upgrade().is_none());
            }
            let entry = &registry.processes[&ProcessKey::Pid(41)];
            assert!(entry.partial.is_empty());
            assert!(entry.partial_order.is_empty());
            let provenance = &entry.baseline[&name].snapshot_id;
            assert!(
                entry
                    .baseline
                    .values()
                    .all(|group| Arc::ptr_eq(&group.snapshot_id, provenance))
            );
            previous = Some((name, Arc::downgrade(provenance)));
        }
        let (last_name, last_provenance) = previous.unwrap();
        let partial = with_pid(snapshot("partial", vec![button("Partial only", None)]), 41);
        let partial_name = issued(
            &mut registry,
            &partial,
            SemanticRegistrationCoverage::Partial,
            "Partial only",
        );
        registry.register(
            &empty_capture("complete-empty", 41),
            SemanticRegistrationCoverage::Complete,
        );
        missing(&registry, "41", &last_name);
        missing(&registry, "41", &partial_name);
        assert!(last_provenance.upgrade().is_none());
        assert!(registry.processes[&ProcessKey::Pid(41)].baseline.is_empty());
        assert!(registry.processes[&ProcessKey::Pid(41)].partial.is_empty());
    }

    #[test]
    fn partial_provenance_exact_boundary_evicts_only_partial_evidence_and_falls_back() {
        assert_eq!(MAX_RETAINED_PARTIAL_CAPTURES_PER_PROCESS, 32);
        let mut registry = SemanticNameRegistry::default();
        let baseline = with_pid(
            snapshot("baseline", vec![button("Save", Some("baseline-save"))]),
            41,
        );
        let save = issued(
            &mut registry,
            &baseline,
            SemanticRegistrationCoverage::Complete,
            "Save",
        );
        let original = selected(&registry, "41", &save);
        let overlay = with_pid(
            snapshot(
                "overlay",
                vec![
                    button("Save", Some("overlay-save")),
                    button("Overlay only", None),
                ],
            ),
            41,
        );
        let overlay_only = issued(
            &mut registry,
            &overlay,
            SemanticRegistrationCoverage::Partial,
            "Overlay only",
        );
        assert_eq!(
            selected(&registry, "41", &save).recorded_handle(),
            Some(&overlay.handle(1))
        );
        let overlay_provenance =
            Arc::downgrade(&registry.processes[&ProcessKey::Pid(41)].partial[&save].snapshot_id);
        let mut partial_names = Vec::new();
        for index in 1..MAX_RETAINED_PARTIAL_CAPTURES_PER_PROCESS {
            let label = format!("Partial {index}");
            let capture = with_pid(
                snapshot(&format!("partial-{index}"), vec![button(&label, None)]),
                41,
            );
            partial_names.push(issued(
                &mut registry,
                &capture,
                SemanticRegistrationCoverage::Partial,
                &label,
            ));
        }
        assert_eq!(
            registry.processes[&ProcessKey::Pid(41)].partial_order.len(),
            32
        );
        selected(&registry, "41", &overlay_only);
        assert!(overlay_provenance.upgrade().is_some());
        let newest = with_pid(snapshot("one-beyond", vec![button("Newest", None)]), 41);
        registry.register(&newest, SemanticRegistrationCoverage::Partial);
        assert_eq!(
            registry.processes[&ProcessKey::Pid(41)].partial_order.len(),
            32
        );
        missing(&registry, "41", &overlay_only);
        assert!(overlay_provenance.upgrade().is_none());
        let fallback = selected(&registry, "41", &save);
        assert!(Arc::ptr_eq(
            fallback.recorded_snapshot_id.as_ref().unwrap(),
            original.recorded_snapshot_id.as_ref().unwrap()
        ));
        assert_eq!(fallback.locator(), original.locator());
        for name in &partial_names {
            selected(&registry, "41", name);
        }
        let oldest_partial = partial_names[0].clone();
        let next = with_pid(snapshot("two-beyond", vec![button("Next", None)]), 41);
        registry.register(&next, SemanticRegistrationCoverage::Partial);
        missing(&registry, "41", &oldest_partial);
        assert_eq!(
            selected(&registry, "41", &save).recorded_handle(),
            Some(&baseline.handle(1))
        );
    }

    #[test]
    fn superseded_partial_provenance_is_reclaimed_promptly_and_empty_partial_costs_no_slot() {
        let mut registry = SemanticNameRegistry::default();
        let first = with_pid(snapshot("first", vec![button("Save", Some("old"))]), 41);
        let name = issued(
            &mut registry,
            &first,
            SemanticRegistrationCoverage::Partial,
            "Save",
        );
        let weak =
            Arc::downgrade(&registry.processes[&ProcessKey::Pid(41)].partial[&name].snapshot_id);
        let second = with_pid(snapshot("second", vec![button("Save", Some("new"))]), 41);
        registry.register(&second, SemanticRegistrationCoverage::Partial);
        assert!(weak.upgrade().is_none());
        assert_eq!(
            registry.processes[&ProcessKey::Pid(41)].partial_order.len(),
            1
        );
        registry.register(
            &empty_capture("empty", 41),
            SemanticRegistrationCoverage::Partial,
        );
        assert_eq!(
            registry.processes[&ProcessKey::Pid(41)].partial_order.len(),
            1
        );
        assert_eq!(
            selected(&registry, "41", &name).recorded_handle(),
            Some(&second.handle(1))
        );
    }

    #[test]
    fn process_capacity_is_real_configurable_lru_with_empty_partial_observation() {
        assert_eq!(DEFAULT_MAX_RETAINED_PROCESSES, 8);
        for capacity in [1, 3, DEFAULT_MAX_RETAINED_PROCESSES] {
            let mut registry = if capacity == DEFAULT_MAX_RETAINED_PROCESSES {
                SemanticNameRegistry::default()
            } else {
                SemanticNameRegistry::new(capacity)
            };
            let mut names = Vec::new();
            for pid in 1..=capacity as u32 {
                let capture = with_pid(
                    snapshot(&format!("process-{pid}"), vec![button("Save", None)]),
                    pid,
                );
                names.push(issued(
                    &mut registry,
                    &capture,
                    SemanticRegistrationCoverage::Complete,
                    "Save",
                ));
            }
            assert_eq!(registry.processes.len(), capacity);
            for (index, name) in names.iter().enumerate() {
                selected(&registry, &(index + 1).to_string(), name);
            }
            registry.register(
                &empty_capture("refresh-oldest", 1),
                SemanticRegistrationCoverage::Partial,
            );
            let beyond = with_pid(
                snapshot("beyond", vec![button("Save", None)]),
                capacity as u32 + 1,
            );
            registry.register(&beyond, SemanticRegistrationCoverage::Complete);
            assert_eq!(registry.processes.len(), capacity);
            let evicted = if capacity == 1 { 1 } else { 2 };
            missing(&registry, &evicted.to_string(), &names[evicted - 1]);
            if capacity > 1 {
                selected(&registry, "1", &names[0]);
            }
        }
        let mut minimum = SemanticNameRegistry::new(0);
        minimum.register(
            &empty_capture("one", 1),
            SemanticRegistrationCoverage::Partial,
        );
        minimum.register(
            &empty_capture("two", 2),
            SemanticRegistrationCoverage::Partial,
        );
        assert_eq!(minimum.max_processes, 1);
        assert_eq!(minimum.processes.len(), 1);
        assert!(!minimum.processes.contains_key(&ProcessKey::Pid(1)));
    }

    #[test]
    fn partial_refresh_replaces_whole_ambiguous_groups_and_preserves_other_names() {
        let mut registry = SemanticNameRegistry::default();
        let complete = with_pid(
            snapshot(
                "complete",
                vec![button("Share", None), button("Other", None)],
            ),
            41,
        );
        let share = issued(
            &mut registry,
            &complete,
            SemanticRegistrationCoverage::Complete,
            "Share",
        );
        let other = SemanticNameDeriver::derive(&complete)
            .into_iter()
            .find(|name| name.label == "Other")
            .unwrap()
            .name;
        let other_context = selected(&registry, "41", &other);
        let duplicate = with_pid(
            snapshot(
                "duplicate",
                vec![button("Share", None), button("Share", None)],
            ),
            41,
        );
        registry.register(&duplicate, SemanticRegistrationCoverage::Partial);
        let SemanticSelection::Ambiguous { candidates, .. } =
            registry.select(&target("41", share.clone()))
        else {
            panic!("whole ambiguous group was not retained");
        };
        assert_eq!(candidates.len(), 2);
        assert_eq!(
            registry.processes[&ProcessKey::Pid(41)].partial[&share]
                .records
                .iter()
                .map(|record| record.handle.clone())
                .collect::<Vec<_>>(),
            vec![duplicate.handle(1), duplicate.handle(2)]
        );
        let unique = with_pid(snapshot("unique", vec![button("Share", None)]), 41);
        registry.register(&unique, SemanticRegistrationCoverage::Partial);
        assert_eq!(
            selected(&registry, "41", &share).recorded_handle(),
            Some(&unique.handle(1))
        );
        assert!(Arc::ptr_eq(
            selected(&registry, "41", &other)
                .recorded_snapshot_id
                .as_ref()
                .unwrap(),
            other_context.recorded_snapshot_id.as_ref().unwrap()
        ));
    }

    #[test]
    fn name_group_freshness_does_not_follow_process_observation_recency() {
        let mut registry = SemanticNameRegistry::new(3);
        let one = with_pid(snapshot("one", vec![button("Save", None)]), 41);
        let save = issued(
            &mut registry,
            &one,
            SemanticRegistrationCoverage::Complete,
            "Save",
        );
        let two = with_pid(snapshot("two", vec![button("Save", None)]), 42);
        registry.register_with_liveness(&two, SemanticRegistrationCoverage::Partial, |_| true);
        let unrelated = with_pid(snapshot("other-name", vec![button("Other", None)]), 41);
        registry.register(&unrelated, SemanticRegistrationCoverage::Partial);
        registry.register(
            &empty_capture("empty", 41),
            SemanticRegistrationCoverage::Partial,
        );
        assert_eq!(selected(&registry, "App", &save).process_id(), Some(42));
        for alias in ["41", "pid:41"] {
            assert_eq!(selected(&registry, alias, &save).process_id(), Some(41));
        }
        let refreshed = with_pid(snapshot("refreshed-save", vec![button("Save", None)]), 41);
        registry.register(&refreshed, SemanticRegistrationCoverage::Partial);
        assert_eq!(
            selected(&registry, "com.example.App", &save).process_id(),
            Some(41)
        );
    }

    #[test]
    fn pidless_evidence_is_isolated_normalized_and_uses_process_capacity() {
        let mut registry = SemanticNameRegistry::new(2);
        let anonymous = snapshot("anonymous", vec![button("Anonymous", None)]);
        let name = issued(
            &mut registry,
            &anonymous,
            SemanticRegistrationCoverage::Complete,
            "Anonymous",
        );
        let pid = with_pid(snapshot("pid", vec![button("Save", None)]), 41);
        let save = issued(
            &mut registry,
            &pid,
            SemanticRegistrationCoverage::Partial,
            "Save",
        );
        missing(&registry, "41", &name);
        assert_eq!(selected(&registry, "App", &name).process_id(), None);
        let mut normalized = snapshot("same-app", vec![button("Other", None)]);
        normalized.app.identifier = Some("COM.EXAMPLE.APP".into());
        registry.register(&normalized, SemanticRegistrationCoverage::Partial);
        assert_eq!(registry.processes.len(), 2);
        selected(&registry, "App", &name);
        let another = with_pid(snapshot("another-process", vec![button("New", None)]), 42);
        registry.register(&another, SemanticRegistrationCoverage::Partial);
        missing(&registry, "41", &save);
        selected(&registry, "App", &name);
        registry.register(
            &snapshot("anonymous-empty", vec![]),
            SemanticRegistrationCoverage::Complete,
        );
        missing(&registry, "App", &name);
        assert_eq!(registry.processes.len(), 2);
    }

    #[test]
    fn partial_replacement_removes_only_proven_dead_same_identity_process_and_checks_live_pid() {
        let mut registry = SemanticNameRegistry::default();
        let old = with_pid(snapshot("old", vec![button("Save", None)]), 41);
        let save = issued(
            &mut registry,
            &old,
            SemanticRegistrationCoverage::Complete,
            "Save",
        );
        let sibling = with_pid(snapshot("sibling", vec![button("Save", None)]), 42);
        registry.register_with_liveness(&sibling, SemanticRegistrationCoverage::Partial, |_| true);
        let mut unrelated = with_pid(snapshot("unrelated", vec![button("Save", None)]), 99);
        unrelated.app.identifier = Some("com.example.other".into());
        registry.register(&unrelated, SemanticRegistrationCoverage::Complete);
        let new = with_pid(snapshot("new", vec![button("Other", None)]), 43);
        registry.register_with_liveness(&new, SemanticRegistrationCoverage::Partial, |pid| {
            pid != 41 && pid != 99
        });
        missing(&registry, "41", &save);
        let retained = selected(&registry, "42", &save);
        selected(&registry, "99", &save);
        assert!(matches!(
            retained.resolve(&old),
            SemanticLookup::Missing { .. }
        ));
        let mut fresh = sibling.clone();
        fresh.id = crate::SnapshotId("fresh".into());
        assert!(matches!(
            retained.resolve(&fresh),
            SemanticLookup::Unique { .. }
        ));
    }

    #[test]
    fn resolution_uses_original_scope_after_partial_and_duplicate_snapshot_ids() {
        let mut registry = SemanticNameRegistry::default();
        let scoped = |title: &str| Node {
            role: "group".into(),
            title: Some(title.into()),
            children: vec![Node {
                value: Some("captured state".into()),
                ..button("Save", None)
            }],
            ..empty_node()
        };
        let original = with_pid(
            snapshot("reused-id", vec![scoped("Left"), scoped("Right")]),
            41,
        );
        let name = registry
            .register(&original, SemanticRegistrationCoverage::Complete)
            .into_iter()
            .find(|name| name.source_index == 2)
            .unwrap()
            .name;
        let other = with_pid(snapshot("reused-id", vec![button("Other", None)]), 42);
        registry.register(&other, SemanticRegistrationCoverage::Complete);
        let partial = with_pid(snapshot("reused-id", vec![button("Different", None)]), 41);
        registry.register(&partial, SemanticRegistrationCoverage::Partial);
        let context = selected(&registry, "41", &name);
        assert_eq!(context.recorded_snapshot_id.as_deref(), Some(&original.id));
        assert_eq!(context.app_name(), "App");
        assert_eq!(context.app_identifier(), Some("com.example.App"));
        let mut fresh = original.clone();
        fresh.id = crate::SnapshotId("fresh".into());
        match context.resolve(&fresh) {
            SemanticLookup::Unique { handle, .. } => assert_eq!(handle, fresh.handle(2)),
            _ => panic!("original scoped evidence did not resolve"),
        }
    }

    #[test]
    fn process_eviction_reclaims_both_baseline_and_partial_provenance() {
        let mut registry = SemanticNameRegistry::new(1);
        let baseline = with_pid(snapshot("baseline", vec![button("Save", None)]), 41);
        let save = issued(
            &mut registry,
            &baseline,
            SemanticRegistrationCoverage::Complete,
            "Save",
        );
        let partial = with_pid(snapshot("partial", vec![button("Other", None)]), 41);
        let other = issued(
            &mut registry,
            &partial,
            SemanticRegistrationCoverage::Partial,
            "Other",
        );
        let entry = &registry.processes[&ProcessKey::Pid(41)];
        let baseline_weak = Arc::downgrade(&entry.baseline[&save].snapshot_id);
        let partial_weak = Arc::downgrade(&entry.partial[&other].snapshot_id);
        registry.register(
            &empty_capture("new-process", 42),
            SemanticRegistrationCoverage::Partial,
        );
        assert!(baseline_weak.upgrade().is_none());
        assert!(partial_weak.upgrade().is_none());
        missing(&registry, "41", &save);
        missing(&registry, "41", &other);
    }

    #[test]
    fn pidless_and_pid_groups_with_same_name_select_newest_without_merging_candidates() {
        let mut registry = SemanticNameRegistry::default();
        let anonymous = snapshot("anonymous", vec![button("Save", Some("anonymous"))]);
        let save = issued(
            &mut registry,
            &anonymous,
            SemanticRegistrationCoverage::Partial,
            "Save",
        );
        let pid = with_pid(snapshot("pid", vec![button("Save", Some("pid"))]), 41);
        registry.register(&pid, SemanticRegistrationCoverage::Partial);
        assert_eq!(selected(&registry, "App", &save).process_id(), Some(41));
        registry.register(&anonymous, SemanticRegistrationCoverage::Partial);
        assert_eq!(selected(&registry, "App", &save).process_id(), None);
        assert_eq!(
            selected(&registry, "pid:41", &save).recorded_handle(),
            Some(&pid.handle(1))
        );
        assert_eq!(registry.processes.len(), 2);
    }
}
