//! The per-action delivery contract, shared by every backend.
//!
//! These names are wire vocabulary: they appear verbatim in tool parameters and action results on
//! macOS, Linux, and Windows alike, and the fixtures under `schema/fixtures/delivery` lock them so
//! the Swift and Rust sides cannot drift apart.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::time::{Duration, Instant};

/// What a single mutating action is allowed to do to the user's session.
///
/// Per action and never daemon state: it is decoded from the request that carries it and is never
/// inherited by anything that runs later.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DeliveryPolicy {
    /// Forbids application activation, system-focus changes, movement of the real pointer, global
    /// keyboard input, and clipboard access. What a caller gets when it says nothing.
    #[default]
    BackgroundOnly,
    /// Permits the backend to escalate this one action to the foreground rung.
    ForegroundPermitted,
}

impl DeliveryPolicy {
    pub const ALL: [DeliveryPolicy; 2] = [
        DeliveryPolicy::BackgroundOnly,
        DeliveryPolicy::ForegroundPermitted,
    ];

    pub fn key(&self) -> &'static str {
        match self {
            DeliveryPolicy::BackgroundOnly => "backgroundOnly",
            DeliveryPolicy::ForegroundPermitted => "foregroundPermitted",
        }
    }

    pub fn permits_foreground(&self) -> bool {
        matches!(self, DeliveryPolicy::ForegroundPermitted)
    }

    /// Decodes the optional `deliveryPolicy` parameter, defaulting to `backgroundOnly`.
    ///
    /// An unknown value fails here, before a target is resolved and before any native side effect,
    /// because a policy the backend does not understand cannot be honoured safely.
    pub fn from_params(params: &Map<String, Value>) -> Result<Self, String> {
        let Some(value) = params.get("deliveryPolicy") else {
            return Ok(DeliveryPolicy::default());
        };
        if value.is_null() {
            return Ok(DeliveryPolicy::default());
        }
        let raw = value
            .as_str()
            .ok_or_else(|| "deliveryPolicy must be a string".to_string())?;
        DeliveryPolicy::ALL
            .into_iter()
            .find(|policy| policy.key() == raw)
            .ok_or_else(|| {
                let known: Vec<&str> = DeliveryPolicy::ALL
                    .iter()
                    .map(DeliveryPolicy::key)
                    .collect();
                format!("deliveryPolicy must be one of: {}", known.join(", "))
            })
    }
}

/// The mechanism that actually delivered an action, classified by observable side effect rather
/// than by the name of the API that produced it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DeliveryRung {
    /// An accessibility-level mutation (AX, UIA, AT-SPI) that neither focused nor activated.
    Semantic,
    /// Target-bound input derived from verified window geometry, delivered without activating the
    /// application and without moving the real pointer.
    Pixel,
    /// Input bound to one application process, delivered without activating it and without
    /// touching the pointer; carries no coordinate.
    ///
    /// Distinct from `Pixel` because the binding is to a process rather than to a verified window:
    /// the application routes the input itself. On macOS this is `CGEventPostToPid` keyboard
    /// input, which the five `*-keyboard-2026-08-16` rows in
    /// `scripts/macos-toolkit-acceptance/results.json` measured reaching the key window of
    /// WebKit, Chromium, Electron, AppKit, and WKWebView targets alike.
    Application,
    /// Global input devices: CGEvent on the HID tap, SendInput, XTest, or a virtual pointer.
    Foreground,
}

impl DeliveryRung {
    pub const ALL: [DeliveryRung; 4] = [
        DeliveryRung::Semantic,
        DeliveryRung::Pixel,
        DeliveryRung::Application,
        DeliveryRung::Foreground,
    ];

    pub fn key(&self) -> &'static str {
        match self {
            DeliveryRung::Semantic => "semantic",
            DeliveryRung::Pixel => "pixel",
            DeliveryRung::Application => "application",
            DeliveryRung::Foreground => "foreground",
        }
    }

    /// Ladder position. Candidates are always enumerated in this order.
    pub fn order(&self) -> u8 {
        match self {
            DeliveryRung::Semantic => 0,
            DeliveryRung::Pixel => 1,
            DeliveryRung::Application => 2,
            DeliveryRung::Foreground => 3,
        }
    }

    pub fn requires_foreground_opt_in(&self) -> bool {
        matches!(self, DeliveryRung::Foreground)
    }
}

/// Whether a background dispatch is accountable for where the real pointer ends up.
///
/// A contract clause is only worth checking where the delivery could have caused it to fail.
/// Someone using the machine while Axon delivers is the normal condition on a personal desktop
/// rather than an anomaly, and a hand on the physical mouse moves the pointer for reasons that
/// have nothing to do with the synthesis. A dispatch that sends no pointer events cannot have
/// moved it, so motion observed around one is exogenous by construction, and asserting the pointer
/// there reports a broken contract on evidence the delivery cannot have produced — a false failure
/// on an action that worked. The observation is reported either way, in `pointerUnchanged`; what
/// this decides is whether it also gates success.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PointerContract {
    /// This dispatch synthesizes pointer input, so where the pointer ends up is a promise it made.
    /// An event that reached the global devices instead of the target would move the real cursor,
    /// and nothing on this side can tell that apart from the person at the machine, so the
    /// observation stands as a failure to prove the rung.
    Asserted,
    /// This dispatch touches no pointing device. Motion around it is reported and judged by nobody.
    Observed,
}

impl PointerContract {
    pub fn is_asserted(self) -> bool {
        matches!(self, PointerContract::Asserted)
    }
}

/// The mechanism class a candidate depends on, so a refusal can name the missing faculty rather
/// than only the blocked rung.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DeliveryCapability {
    /// Performing a named accessibility action on a resolved element.
    SemanticAction,
    /// Setting an accessibility value directly on a resolved element.
    SemanticValue,
    /// Process- or window-targeted input that never touches global devices.
    BackgroundPixelInput,
    /// Global input devices shared with the human at the keyboard.
    GlobalInput,
    /// The system clipboard. Modelled so a future fallback cannot silently introduce it; no ladder
    /// in Axon contains a clipboard candidate, and the planner refuses one on sight.
    Clipboard,
}

impl DeliveryCapability {
    pub const ALL: [DeliveryCapability; 5] = [
        DeliveryCapability::SemanticAction,
        DeliveryCapability::SemanticValue,
        DeliveryCapability::BackgroundPixelInput,
        DeliveryCapability::GlobalInput,
        DeliveryCapability::Clipboard,
    ];

    pub fn key(&self) -> &'static str {
        match self {
            DeliveryCapability::SemanticAction => "semanticAction",
            DeliveryCapability::SemanticValue => "semanticValue",
            DeliveryCapability::BackgroundPixelInput => "backgroundPixelInput",
            DeliveryCapability::GlobalInput => "globalInput",
            DeliveryCapability::Clipboard => "clipboard",
        }
    }

    /// Capabilities Axon will never dispatch through, at any policy.
    pub fn is_forbidden(&self) -> bool {
        matches!(self, DeliveryCapability::Clipboard)
    }
}

/// Why delivery stopped before any native side effect.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DeliveryRefusalReason {
    /// The only remaining rung was foreground and the action did not permit it.
    ForegroundNotPermitted,
    /// No target-bound mechanism on this platform, compositor, toolkit, or window could carry the
    /// action without global input.
    BackgroundPixelUnsupported,
    /// The request named coordinates that cannot be bound to an application and window.
    TargetIdentityUnavailable,
    /// A clipboard-backed candidate was offered. Always refused.
    ClipboardForbidden,
    /// Foreground escalation could not prove the target became frontmost, so nothing was posted.
    ActivationNotProved,
    /// This rung's mechanism does not exist on this backend, so the action has no way to run.
    NoDeliveryCandidate,
}

impl DeliveryRefusalReason {
    pub const ALL: [DeliveryRefusalReason; 6] = [
        DeliveryRefusalReason::ForegroundNotPermitted,
        DeliveryRefusalReason::BackgroundPixelUnsupported,
        DeliveryRefusalReason::TargetIdentityUnavailable,
        DeliveryRefusalReason::ClipboardForbidden,
        DeliveryRefusalReason::ActivationNotProved,
        DeliveryRefusalReason::NoDeliveryCandidate,
    ];

    pub fn key(&self) -> &'static str {
        match self {
            DeliveryRefusalReason::ForegroundNotPermitted => "foregroundNotPermitted",
            DeliveryRefusalReason::BackgroundPixelUnsupported => "backgroundPixelUnsupported",
            DeliveryRefusalReason::TargetIdentityUnavailable => "targetIdentityUnavailable",
            DeliveryRefusalReason::ClipboardForbidden => "clipboardForbidden",
            DeliveryRefusalReason::ActivationNotProved => "activationNotProved",
            DeliveryRefusalReason::NoDeliveryCandidate => "noDeliveryCandidate",
        }
    }
}

/// A rung the ladder walked past, and the obstacle that stopped it there.
///
/// Which refusal is *reported* is a ranking decision, and the ranking is right: among rungs that
/// would otherwise work, the policy boundary is the most actionable thing a caller can be told.
/// The obstacles below it are ranked against nothing, and they are where the platform-specific
/// evidence lives — the toolkit and version that declined, the window class with no verified
/// message path. A caller told only `foregroundNotPermitted` learns to opt in and learns nothing
/// about whether the quiet rung would ever work against this target, which is a different piece of
/// advice. So the winning reason keeps its place and every other obstacle rides along beside it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeliveryObstacle {
    pub rung: DeliveryRung,
    pub reason: DeliveryRefusalReason,
    pub message: String,
}

impl From<DeliveryRefusal> for DeliveryObstacle {
    fn from(refusal: DeliveryRefusal) -> Self {
        Self {
            rung: refusal.required_rung,
            reason: refusal.reason,
            message: refusal.message,
        }
    }
}

/// A refusal is an action result, not a transport error: the request was well formed and the
/// target resolved, and the backend declined.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeliveryRefusal {
    pub reason: DeliveryRefusalReason,
    /// The rung the action would have needed to reach to be delivered.
    pub required_rung: DeliveryRung,
    /// The mechanism class that was missing or forbidden, when one is responsible.
    pub capability: Option<DeliveryCapability>,
    pub message: String,
    /// Every other rung the ladder walked past, in ladder order, each carrying its own obstacle.
    /// Empty for a refusal that no ladder walk produced, such as one raised by a foreground
    /// transaction that had already been selected.
    pub also_refused: Vec<DeliveryObstacle>,
}

impl DeliveryRefusal {
    pub fn new(
        reason: DeliveryRefusalReason,
        required_rung: DeliveryRung,
        capability: Option<DeliveryCapability>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            reason,
            required_rung,
            capability,
            message: message.into(),
            also_refused: Vec::new(),
        }
    }

    /// Attaches the obstacles a ladder walk collected. Private on purpose: the planner is the only
    /// thing that walks a ladder, so it is the only thing that can honestly say what was walked
    /// past.
    fn also_refusing(mut self, obstacles: Vec<DeliveryObstacle>) -> Self {
        self.also_refused = obstacles;
        self
    }
}

/// Evidence that a foreground escalation was transactional: what held the foreground before, what
/// the backend did to it, and whether the session was handed back.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForegroundCleanup {
    pub prior_app: Option<String>,
    pub prior_app_process_identifier: Option<i64>,
    /// True when the target already held the foreground, so no activation was performed.
    pub already_frontmost: bool,
    /// True when the target was observed frontmost before anything was posted.
    pub activation_proved: bool,
    /// Whether the prior application was observed frontmost again after restoration was attempted.
    /// Reported as cleanup evidence; it is not a condition of foreground-rung success.
    pub restored: bool,
    /// Whether the pointer was restored after an attempt. None means the dispatch never moved it,
    /// so there was nothing to put back. This is reported evidence, not a success condition.
    pub pointer_restored: Option<bool>,
    pub message: Option<String>,
}

/// One rung of an action's delivery ladder.
///
/// A candidate the runtime cannot satisfy right now still belongs in the ladder, carrying the
/// reason it is unavailable, so a refusal names the missing faculty instead of falling silently
/// through to a louder mechanism.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeliveryCandidate {
    pub rung: DeliveryRung,
    pub capability: DeliveryCapability,
    /// The mechanism reported when this candidate dispatches, for example `UIA Invoke` or
    /// `SendInput`.
    pub mechanism: String,
    /// Set when this candidate exists in principle but cannot run against this target right now.
    pub unavailable: Option<DeliveryRefusalReason>,
    pub unavailable_message: Option<String>,
}

impl DeliveryCandidate {
    pub fn available(
        rung: DeliveryRung,
        capability: DeliveryCapability,
        mechanism: impl Into<String>,
    ) -> Self {
        Self {
            rung,
            capability,
            mechanism: mechanism.into(),
            unavailable: None,
            unavailable_message: None,
        }
    }

    pub fn unavailable(
        rung: DeliveryRung,
        capability: DeliveryCapability,
        mechanism: impl Into<String>,
        reason: DeliveryRefusalReason,
        message: impl Into<String>,
    ) -> Self {
        Self {
            rung,
            capability,
            mechanism: mechanism.into(),
            unavailable: Some(reason),
            unavailable_message: Some(message.into()),
        }
    }

    pub fn is_available(&self) -> bool {
        self.unavailable.is_none() && !self.capability.is_forbidden()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeliverySelection {
    Candidate(DeliveryCandidate),
    Refusal(DeliveryRefusal),
}

/// Records a blocked candidate, keeping the newest as the refusal that will be reported and
/// demoting the one it supersedes to an obstacle. The walk is in ladder order, so the obstacles
/// stay in it too.
fn supersede(
    blocked: &mut Option<DeliveryRefusal>,
    walked_past: &mut Vec<DeliveryObstacle>,
    refusal: DeliveryRefusal,
) {
    if let Some(previous) = blocked.replace(refusal) {
        walked_past.push(previous.into());
    }
}

/// Chooses the rung an action will use before anything native happens.
///
/// The ladder is fixed per action and ordered semantic, pixel, application, then foreground. The planner's
/// only job is to answer which of those the caller's policy and the current runtime allow, and to
/// explain the answer when it is none of them.
pub fn select_delivery(
    candidates: &[DeliveryCandidate],
    policy: DeliveryPolicy,
    after: Option<DeliveryRung>,
) -> DeliverySelection {
    let mut ordered: Vec<&DeliveryCandidate> = candidates.iter().collect();
    ordered.sort_by_key(|candidate| candidate.rung.order());

    let mut blocked: Option<DeliveryRefusal> = None;
    let mut walked_past: Vec<DeliveryObstacle> = Vec::new();
    for candidate in ordered {
        if after.is_some_and(|after| candidate.rung.order() <= after.order()) {
            continue;
        }
        if candidate.capability.is_forbidden() {
            supersede(
                &mut blocked,
                &mut walked_past,
                DeliveryRefusal::new(
                    DeliveryRefusalReason::ClipboardForbidden,
                    candidate.rung,
                    Some(candidate.capability),
                    format!(
                        "{} would deliver through the {} capability, which Axon never uses",
                        candidate.mechanism,
                        candidate.capability.key()
                    ),
                ),
            );
            continue;
        }
        // A rung the runtime cannot offer is reported as missing whatever the policy says:
        // telling a caller to opt in to a mechanism that does not exist would be a lie.
        if let Some(unavailable) = candidate.unavailable {
            supersede(
                &mut blocked,
                &mut walked_past,
                DeliveryRefusal::new(
                    unavailable,
                    candidate.rung,
                    Some(candidate.capability),
                    candidate.unavailable_message.clone().unwrap_or_else(|| {
                        format!("{} is unavailable for this target", candidate.mechanism)
                    }),
                ),
            );
            continue;
        }
        if candidate.rung.requires_foreground_opt_in() && !policy.permits_foreground() {
            // Among rungs that would otherwise work, the policy boundary is the most actionable
            // thing a caller can be told, so it outranks any capability gap below it. What the
            // gaps below still have to say travels in `alsoRefused` rather than being dropped.
            supersede(
                &mut blocked,
                &mut walked_past,
                DeliveryRefusal::new(
                    DeliveryRefusalReason::ForegroundNotPermitted,
                    candidate.rung,
                    Some(candidate.capability),
                    // The caller can act on this one, so the message says how.
                    format!(
                        "{} requires foreground delivery, which {} forbids; retry this action \
                         with deliveryPolicy foregroundPermitted to allow it",
                        candidate.mechanism,
                        policy.key()
                    ),
                ),
            );
            continue;
        }
        return DeliverySelection::Candidate(candidate.clone());
    }

    DeliverySelection::Refusal(match blocked {
        Some(refusal) => refusal.also_refusing(walked_past),
        // Nothing declined this action; it simply has no mechanism, so there is no obstacle to
        // report beyond the absence itself.
        None => DeliveryRefusal::new(
            DeliveryRefusalReason::NoDeliveryCandidate,
            match after {
                Some(DeliveryRung::Semantic) => DeliveryRung::Pixel,
                Some(DeliveryRung::Pixel) => DeliveryRung::Application,
                Some(_) => DeliveryRung::Foreground,
                None => DeliveryRung::Semantic,
            },
            None,
            "No delivery mechanism remains for this action",
        ),
    })
}

/// The four stable fields every action result carries, whatever the backend.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeliveryOutcome {
    pub policy: DeliveryPolicy,
    pub delivery: Option<DeliveryRung>,
    pub dispatch_success: bool,
    pub refusal: Option<DeliveryRefusal>,
}

impl DeliveryOutcome {
    /// A rung carried the action. Dispatch is evidence, not goal success.
    pub fn dispatched(policy: DeliveryPolicy, delivery: DeliveryRung) -> Self {
        Self {
            policy,
            delivery: Some(delivery),
            dispatch_success: true,
            refusal: None,
        }
    }

    /// Nothing was dispatched, and the refusal says why.
    pub fn refused(policy: DeliveryPolicy, refusal: DeliveryRefusal) -> Self {
        Self {
            policy,
            delivery: None,
            dispatch_success: false,
            refusal: Some(refusal),
        }
    }

    /// Renders the outcome as the top-level result fields, leaving any sibling keys alone.
    pub fn merge_into(&self, object: &mut Map<String, Value>) {
        object.insert("deliveryPolicy".into(), json!(self.policy.key()));
        object.insert(
            "delivery".into(),
            match self.delivery {
                Some(rung) => json!(rung.key()),
                None => Value::Null,
            },
        );
        object.insert("dispatchSuccess".into(), json!(self.dispatch_success));
        object.insert(
            "refusal".into(),
            match &self.refusal {
                Some(refusal) => serde_json::to_value(refusal).unwrap_or(Value::Null),
                None => Value::Null,
            },
        );
    }

    /// The complete action-result object for a refusal, ready to return from a tool.
    pub fn refusal_result(policy: DeliveryPolicy, refusal: DeliveryRefusal) -> Value {
        let outcome = DeliveryOutcome::refused(policy, refusal.clone());
        let mut object = Map::new();
        object.insert("success".into(), json!(false));
        object.insert("strategy".into(), json!("refused"));
        object.insert("message".into(), json!(refusal.message));
        object.insert(
            "dispatch".into(),
            json!({"success": false, "mechanism": Value::Null}),
        );
        object.insert(
            "verification".into(),
            json!({"verified": false, "reason": refusal.message}),
        );
        outcome.merge_into(&mut object);
        Value::Object(object)
    }
}

/// Whether a `verification` object claims the goal was actually proved.
///
/// Anything that is not an explicit `verified: true` is unverified. A missing field, a malformed
/// one, or a value of the wrong type is precisely the state this rule exists to refuse to promote,
/// so none of them may read as proof.
fn verified(verification: &Value) -> bool {
    verification
        .get("verified")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// The `success` of an action that reached a rung and dispatched.
///
/// Two independent things have to hold, and the contract keeps them independent, which is why this
/// takes both rather than either alone. `verification` is the action's own evidence that the
/// intended semantic result happened — a readback — and without it a
/// dispatch proves only that the mechanism accepted what it was handed. `rung_held` is whatever the
/// carrying rung separately promised: at the pixel rung, that the send completed and left the
/// foreground and the real pointer alone; at the foreground rung, that the target was proved
/// frontmost and exactly one action was dispatched. Foreground restoration is still attempted and
/// reported, but does not gate success. Neither rung promise stands in for verification, and a rung
/// that kept its own promise perfectly has still not shown that the target acted.
///
/// `click` and `keyboard` declare no postcondition on any backend, so a clean dispatch of one
/// reports `dispatchSuccess: true` alongside `success: false`. `invoke` and `scroll` do the same
/// except where a backend reads the effect back: macOS verifies an `invoke` that opened a menu, and
/// Windows verifies a delta `scroll` by comparing the scroll position before and after. An
/// unverified result is the contract working rather than a shortfall in the backend: a target that
/// examined the input and did nothing is indistinguishable from one that acted on it, from this
/// side, and a caller has to be able to tell "your click was delivered" from "your click worked".
pub fn goal_success(verification: &Value, rung_held: bool) -> bool {
    rung_held && verified(verification)
}

/// What a foreground escalation produced, alongside the evidence that it was transactional.
pub struct ForegroundDispatch<T> {
    /// None when nothing was dispatched, which happens only when activation could not be proved.
    pub value: Option<T>,
    pub cleanup: ForegroundCleanup,
    pub refusal: Option<DeliveryRefusal>,
    /// How the input completion barrier ended, for a dispatch that posted input and succeeded.
    pub settlement: Option<crate::InputSettlement>,
}

/// Reads the focused state an input will be predicted from, before it is posted. A wheel is never
/// read, so it reads nothing here either.
pub fn read_input_baseline<B>(
    backend: &mut B,
    scope: crate::FocusScope,
    posted: crate::PostedInput<'_>,
) -> Option<crate::FocusedInputState>
where
    B: crate::PlatformBackend + ?Sized,
{
    posted
        .reads_focus()
        .then(|| {
            backend.focused_input_state(
                scope,
                Duration::from_millis(crate::InputSettler::BASELINE_READ_BUDGET_MS),
            )
        })
        .flatten()
}

/// The input completion barrier, run after a post returned and before anything else happens to
/// the session. Every rung that posts input calls this one function, so they all
/// wait identically.
pub fn settle_posted_input<B>(
    backend: &mut B,
    scope: crate::FocusScope,
    posted: crate::PostedInput<'_>,
    baseline: Option<crate::FocusedInputState>,
) -> crate::InputSettlement
where
    B: crate::PlatformBackend + ?Sized,
{
    let expected = crate::expectation(posted, baseline.as_ref(), backend.select_all_modifier());
    crate::InputSettler::default().settle(
        expected,
        baseline.as_ref(),
        |left| backend.focused_input_state(scope, Duration::from_millis(left)),
        &crate::SystemClock::default(),
    )
}

/// Who a foreground escalation is aimed at.
///
/// Deliberately not an `Option<&str>`. "I could not work out which application owns this target"
/// and "the caller explicitly addressed whatever is frontmost" are different requests with
/// different correct behaviour, and collapsing them into `None` is how an action that resolved a
/// specific element ends up dispatching global input with no activation and no proof.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ForegroundTarget<'a> {
    /// Bring this application forward and prove it came forward before dispatching anything.
    Application(&'a str),
    /// The caller addressed whatever holds the foreground, so there is nothing to activate and
    /// nothing to restore. Only correct for an action that named no target of its own.
    Frontmost,
}

/// How far the pointer may sit from where it started and still count as never having moved. The
/// same half-pixel tolerance the macOS executor uses, so the two report `pointerRestored`
/// identically.
const POINTER_TOLERANCE: f64 = 0.5;

/// How long an observable session change is given to happen, and how often it is looked for.
///
/// Activation is asynchronous on every platform: the request goes to a window manager or window
/// server that changes the focus in its own time, and under X11 it is a client message that has not
/// even been delivered when the request returns. Reading the foreground back once, immediately,
/// would report almost every real activation as unproved and refuse to dispatch. The macOS executor
/// settles on the same budget for the same reason.
const SETTLE_TIMEOUT: Duration = Duration::from_millis(750);
const SETTLE_INTERVAL: Duration = Duration::from_millis(25);

/// Bounded wait for a session change to become observable. Never blocks past the budget, so a
/// window manager that refuses to cooperate produces an unproved activation rather than a hung
/// daemon.
fn settle(mut observed: impl FnMut() -> bool) -> bool {
    if observed() {
        return true;
    }
    let deadline = Instant::now() + SETTLE_TIMEOUT;
    while Instant::now() < deadline {
        std::thread::sleep(SETTLE_INTERVAL);
        if observed() {
            return true;
        }
    }
    false
}

fn pointer_matches(observed: (f64, f64), origin: (f64, f64)) -> bool {
    (observed.0 - origin.0).abs() < POINTER_TOLERANCE
        && (observed.1 - origin.1).abs() < POINTER_TOLERANCE
}

/// The transaction stopped before dispatching. Nothing was posted, and `restored` says whether the
/// session is as the user left it.
fn not_dispatched<T>(
    prior_app: Option<String>,
    prior_app_process_identifier: Option<i64>,
    restored: bool,
    cleanup_message: &str,
    refusal_message: &str,
) -> ForegroundDispatch<T> {
    ForegroundDispatch {
        value: None,
        cleanup: ForegroundCleanup {
            prior_app,
            prior_app_process_identifier,
            already_frontmost: false,
            activation_proved: false,
            restored,
            pointer_restored: None,
            message: Some(cleanup_message.into()),
        },
        refusal: Some(DeliveryRefusal::new(
            DeliveryRefusalReason::ActivationNotProved,
            DeliveryRung::Foreground,
            Some(DeliveryCapability::GlobalInput),
            refusal_message,
        )),
        settlement: None,
    }
}

/// Puts the pointer back where the dispatch found it.
///
/// `None` means the dispatch never moved it, so there was nothing to put back — which is why the
/// field is an `Option<bool>` rather than a bool that would have to lie in that case.
fn restore_pointer<B>(backend: &mut B, origin: Option<(f64, f64)>) -> Option<bool>
where
    B: crate::PlatformBackend + ?Sized,
{
    let origin = origin?;
    let at_origin = |backend: &mut B| {
        backend
            .pointer_location()
            .ok()
            .flatten()
            .is_some_and(|now| pointer_matches(now, origin))
    };
    // A location that cannot be read is treated as moved. Warping a pointer that never left is
    // harmless; leaving one where synthetic input put it is not.
    if at_origin(backend) {
        return None;
    }
    if !backend.move_pointer(origin).unwrap_or(false) {
        return Some(false);
    }
    Some(settle(|| at_origin(backend)))
}

/// Runs one action in the foreground and hands the session back.
///
/// The order is fixed and is the whole point: capture the prior foreground, activate the target,
/// **prove** it came forward, dispatch exactly once, then restore. If activation cannot be proved,
/// nothing is dispatched at all — posting global input at that moment would send it wherever the
/// user happens to be working. Restoration runs whether or not the dispatch succeeded, and puts the
/// pointer back before the window, so the cursor is home by the time the user's application returns.
///
/// `restores_pointer` is the caller's statement that this dispatch moves the real cursor. A pointer
/// click sets it; keyboard input does not, and capturing a pointer it never touches would report a
/// restoration that did not happen.
///
/// `posted` names the input `body` posts. A successful post is then held at the input completion
/// barrier ([`settle_posted_input`]) until its effect is observed or bounded, still inside the
/// transaction: restoring first would let keys still queued for the target land in the prior
/// application instead.
pub fn dispatch_in_foreground<B, T, E>(
    backend: &mut B,
    target: ForegroundTarget<'_>,
    restores_pointer: bool,
    posted: Option<crate::PostedInput<'_>>,
    body: impl FnOnce(&mut B) -> Result<T, E>,
) -> ForegroundDispatch<Result<T, E>>
where
    B: crate::PlatformBackend + ?Sized,
{
    let target = match target {
        ForegroundTarget::Frontmost => None,
        ForegroundTarget::Application(app) => Some(app),
    };
    // "The foreground could not be read" and "nothing holds the foreground" are different answers,
    // and collapsing them is how an escalation activates a target with no idea what to put back.
    // `Frontmost` is exempt because it activates nothing and so has nothing to restore.
    let prior = match backend.frontmost_application() {
        Ok(prior) => prior,
        Err(_) if target.is_none() => None,
        Err(_) => {
            return not_dispatched(
                None,
                None,
                true,
                "The prior foreground application could not be read; no events were posted",
                "Foreground delivery could not read the application it would have to restore, so \
                 nothing was posted",
            );
        }
    };
    let prior_process = prior
        .as_deref()
        .and_then(|prior| backend.application_process_identifier(prior));
    let already_frontmost = match target {
        None => true,
        Some(target) => prior.as_deref() == Some(target),
    };

    let frontmost_is = |backend: &mut B, expected: &str| {
        backend.frontmost_application().ok().flatten().as_deref() == Some(expected)
    };

    let mut activation_proved = already_frontmost;
    if let (false, Some(target)) = (already_frontmost, target) {
        let accepted = backend.activate_application(target).unwrap_or(false);
        activation_proved = accepted && settle(|| frontmost_is(backend, target));
    }

    let restore = |backend: &mut B| -> bool {
        match (&prior, already_frontmost) {
            (_, true) | (None, _) => true,
            (Some(prior), false) => {
                if frontmost_is(backend, prior) {
                    return true;
                }
                backend.activate_application(prior).unwrap_or(false)
                    && settle(|| frontmost_is(backend, prior))
            }
        }
    };

    let prior_identity = prior.clone();
    if !activation_proved {
        let restored = restore(backend);
        return not_dispatched(
            prior_identity,
            prior_process,
            restored,
            "No events were posted",
            "Foreground delivery could not prove the target became frontmost, so nothing was posted",
        );
    }

    // Captured only for a dispatch that moves the cursor. `Ok(None)` is a backend with no pointer;
    // an `Err` is a backend that has one and cannot read it, and posting input we could not undo is
    // the behaviour this transaction exists to prevent.
    let pointer_before = if restores_pointer {
        match backend.pointer_location() {
            Ok(location) => location,
            Err(_) => {
                // The target is already forward by now, so this refusal has a proved activation to
                // report and a foreground to undo. Reusing the unproved shape here would describe
                // an event that did not happen.
                let restored = restore(backend);
                return ForegroundDispatch {
                    value: None,
                    cleanup: ForegroundCleanup {
                        prior_app: prior_identity,
                        prior_app_process_identifier: prior_process,
                        already_frontmost,
                        activation_proved: true,
                        restored,
                        pointer_restored: None,
                        message: Some(
                            "The pointer could not be read; no events were posted".into(),
                        ),
                    },
                    refusal: Some(DeliveryRefusal::new(
                        DeliveryRefusalReason::ActivationNotProved,
                        DeliveryRung::Foreground,
                        Some(DeliveryCapability::GlobalInput),
                        "Foreground delivery could not read the pointer it would have to restore, \
                         so nothing was posted",
                    )),
                    settlement: None,
                };
            }
        }
    } else {
        None
    };

    // The target's own process when it has one, so the barrier reads the element the input was
    // aimed at even if something else takes the foreground meanwhile.
    let watched = posted.map(|posted| {
        let scope = target
            .and_then(|target| backend.application_process_identifier(target))
            .map_or(crate::FocusScope::Frontmost, crate::FocusScope::Process);
        (scope, posted, read_input_baseline(backend, scope, posted))
    });
    let value = body(backend);
    let settlement = match (&value, watched) {
        (Ok(_), Some((scope, posted, baseline))) => {
            Some(settle_posted_input(backend, scope, posted, baseline))
        }
        _ => None,
    };
    let pointer_restored = restore_pointer(backend, pointer_before);
    let restoration_restriction = if already_frontmost || prior.is_none() {
        None
    } else {
        backend.post_dispatch_restoration_restriction()
    };
    let restored = restoration_restriction.is_none() && restore(backend);
    ForegroundDispatch {
        value: Some(value),
        cleanup: ForegroundCleanup {
            prior_app: prior_identity,
            prior_app_process_identifier: prior_process,
            already_frontmost,
            activation_proved: true,
            restored,
            pointer_restored,
            message: match (restoration_restriction, restored, pointer_restored) {
                (Some(reason), _, _) => Some(reason.into()),
                (None, false, _) => {
                    Some("The prior application did not return to the foreground".into())
                }
                (None, true, Some(false)) => {
                    Some("The pointer did not return to where the dispatch found it".into())
                }
                (None, true, _) => None,
            },
        },
        refusal: None,
        settlement,
    }
}
