//! Linux AT-SPI backend and v1 JSON-RPC tool router.

use axon_core::{
    AppQuery, AxnRunner, Capability, Confidence, DeliveryCandidate, DeliveryCapability,
    DeliveryOutcome, DeliveryPolicy, DeliveryRefusal, DeliveryRefusalReason, DeliveryRung,
    DeliverySelection, DiffPolicy, DispatchOutcome, ExpectedFact, ForegroundTarget, JsonRpcError,
    JsonRpcId, JsonRpcRequest, JsonRpcResponse, KeyboardIntent, PlatformBackend, PointerContract,
    PostedInput, RecognizedText, Resolution, ResolutionStatus, RunEnvelope, Screenshot,
    SemanticNameRegistry, SemanticRegistrationCoverage, SemanticSelection, Snapshot,
    SnapshotHandle, TextLocationResolver, TextLocationSource, TextLocationTarget, ToolDispatcher,
    classify_semantic_diff, dispatch_in_foreground, goal_success, prepare_run, select_delivery,
};
use serde_json::{Map, Value, json};
use std::{
    thread,
    time::{Duration, Instant},
};

pub mod keys;
pub mod lifecycle;
#[cfg(target_os = "linux")]
mod ocr;
/// The measured table of which toolkits act on background, window-targeted input. Pure, and public
/// so its entries can be read next to the fixtures they cite.
pub mod pixel;
/// The pure half of global input observation: how an X11 core event becomes a recorded keystroke
/// or pointer event, and how this daemon's own synthetic input is kept out of the recording. No X
/// server and no accessibility bus, so the hosted suite runs all of it on every platform.
pub mod recording;
/// The daemon's local socket transport, in the library so its resilience to hostile clients is
/// testable without a desktop or an AT-SPI bus.
#[cfg(unix)]
pub mod socket;

#[cfg(target_os = "linux")]
mod platform;
#[cfg(target_os = "linux")]
pub mod portal;
#[cfg(target_os = "linux")]
pub mod screencast;
#[cfg(target_os = "linux")]
pub use platform::LinuxBackend;
/// The bound a withholding provider is given to publish, and the marker carried by a subtree it
/// never published. Public so the hermetic AT-SPI test asserts against the values the backend uses
/// rather than restating them, which is the kind of duplication that drifts silently.
#[cfg(target_os = "linux")]
pub use platform::{ACTIVATION_TIMEOUT, CHILD_NOT_PUBLISHED};
/// The X11 half of the Linux backend, public so the hermetic foreground test can drive it against
/// a real X server without a desktop session.
#[cfg(target_os = "linux")]
pub mod x11;
/// The RECORD half of global input observation: two connections to the X server, a listener thread
/// that must keep reading, and the decode from recorded bytes into raw events.
#[cfg(target_os = "linux")]
pub mod xrecord;

/// Tools this backend does not implement at all. These are not delivery decisions: the request
/// names something the Linux daemon has no code path for, which stays a JSON-RPC error.
const EXCLUDED: &[(&str, &str)] = &[
    ("navigate", "BrowserScripting"),
    ("windows", "BrowserScripting"),
    ("tabs", "BrowserScripting"),
    ("drag", "PointerDrag"),
    ("scroll", "Scroll"),
    ("permit", "PermissionPrompt"),
];

/// What the pixel rung reports as its mechanism: events sent to one window this backend resolved,
/// under the delivery variant the acceptance table names for that window's toolkit.
const PIXEL_MECHANISM: &str = "X11 window-targeted XSendEvent";

/// Why `keyboard` has no application rung here: the rung exists in the shared vocabulary because
/// macOS measured one, and nobody has measured a process-targeted keyboard mechanism on X11. The
/// planner sorts candidates by rung, so this sits between the pixel and foreground rungs.
const NO_APPLICATION_KEYBOARD: &str =
    "no application-scoped keyboard mechanism has been measured on X11";

/// Why `drag` has no pixel rung, and will not get one in this shape.
///
/// A drag holds a button down across a whole gesture. Nothing in the acceptance table covers that:
/// the harness measured a press immediately followed by a release, and a toolkit that acts on one
/// says nothing about what it does with a button left held by a window it cannot see move.
const NO_DRAG_PIXEL: &str = "a drag holds a button down across a whole gesture, and the measured \
     toolkit acceptance covers only a press and release delivered together";

/// Why a `keyboard` request that names no application cannot travel the pixel rung.
const NO_KEYBOARD_TARGET: &str = "keyboard input naming no application is addressed at whatever \
     holds the foreground, so there is no target window to bind it to";

/// Why a resolved target with no owning application cannot travel the pixel rung either.
const NO_RESOLVED_APPLICATION: &str = "the resolved target's owning application could not be \
     identified, so no window can be bound to it and nothing can be revalidated before dispatch";

/// Why the foreground rung is withheld rather than merely gated behind the opt-in.
///
/// On this backend that means one of three sessions: no X display to connect to, a Wayland session
/// whose compositor neither permits synthetic input nor exposes its foreground to X11, or an X11
/// session with no EWMH-capable window manager to read and set the active window through. The
/// backend's capability report names which one, and that reason reaches the caller ahead of this
/// message.
const NO_FOREGROUND_TRANSACTION: &str = "this Linux session cannot capture the foreground, activate \
     the requested target, and prove that activation before dispatch";

pub struct Router<B> {
    backend: B,
    snapshot: Option<Snapshot>,
    semantic_names: SemanticNameRegistry,
    observation_redaction: axon_core::ObservationRedactionContext,
    daemon: axon_core::NativeDaemonState,
    recorder: Option<axon_core::UserActionRecorder>,
}

pub struct VisualObservation {
    pub screenshot: Option<Screenshot>,
    pub recognized_text: Vec<RecognizedText>,
    /// The window every recognized frame was placed against.
    ///
    /// Recognized coordinates are only meaningful relative to the window that was photographed, and
    /// which window that was cannot be re-derived downstream: repeating the selection can answer
    /// differently, and picking the first window that happens to contain a point is wrong exactly
    /// when two windows of one application overlap. So provenance travels with the observation.
    pub source_window: Option<SourceWindow>,
}

/// The window a visual observation was taken from: durable identity, and the geometry it had then.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SourceWindow {
    /// The native window identity, which survives the window moving.
    pub id: u32,
    pub frame: axon_core::Rect,
}

fn application_enumeration<T: serde::Serialize>(apps: Vec<T>) -> Value {
    json!({"apps": apps})
}

/// Replay targets may carry recording-only locator evidence. Native tool decoding receives only
/// the primitive semantic target; the shared runner remains responsible for registering the
/// attached locator before crossing this boundary.
fn attach_target_resolution(result: &mut Value, resolution: &axon_core::TargetResolution) {
    let Some(object) = result.as_object_mut() else {
        return;
    };
    object.remove("resolution");
    object.insert(
        "targetResolution".into(),
        serde_json::to_value(resolution).expect("target resolution serializes"),
    );
}

fn primitive_dispatch_params(params: &Map<String, Value>) -> Map<String, Value> {
    let mut params = params.clone();
    for key in ["target", "from", "to"] {
        let Some(Value::Object(target)) = params.get_mut(key) else {
            continue;
        };
        if target.get("app").and_then(Value::as_str).is_some()
            && target.get("name").and_then(Value::as_str).is_some()
        {
            target.retain(|field, _| field == "app" || field == "name");
        }
    }

    params
}

pub trait PointerTargetVerifier: PlatformBackend {
    fn verify_pointer_target(
        &mut self,
        handle: &SnapshotHandle,
        point: (f64, f64),
    ) -> Result<bool, axon_core::BackendError>;

    /// One window's current on-screen rectangle, by the identity capture recorded for it, or `None`
    /// when the window server did not answer.
    ///
    /// Deliberately not expressed through `verify_pointer_target`, which collapses "did not answer"
    /// into "does not cover". A bounds guard has to keep those apart: refusing a click because a
    /// geometry read failed would ground a working action on a transient fault, while treating a
    /// real miss as an unanswered query would dispatch into another window's territory.
    fn window_rect(
        &mut self,
        window: u32,
    ) -> Result<Option<axon_core::Rect>, axon_core::BackendError>;
}

/// A target-bound input mechanism: events delivered to one verified window, without activating the
/// application and without moving the real pointer.
///
/// This is the pixel rung's whole contract expressed as a seam. The router that decides *when* to
/// use it is platform-neutral and testable on any machine against a fake; the mechanism behind it
/// is an X11 conversation with a live toolkit and is not.
pub trait BackgroundPixelInput: PlatformBackend {
    fn capture_visuals(
        &mut self,
        app: &AppQuery,
        screenshot: bool,
        screen_text: bool,
    ) -> Result<VisualObservation, axon_core::BackendError> {
        let image = (screenshot || screen_text)
            .then(|| self.screenshot(app))
            .transpose()?;
        if screen_text {
            return Err(axon_core::BackendError::Capability {
                capability: Capability::Screenshot,
                reason: "screen text recognition is unavailable on this backend".into(),
                diagnostic: None,
            });
        }
        Ok(VisualObservation {
            screenshot: image,
            recognized_text: Vec::new(),
            source_window: None,
        })
    }
    /// Resolves a delivery plan for one click at a point inside a resolved element. Pure
    /// inspection with no native side effect, because the planner may discard the result and
    /// refuse before anything is allowed to happen.
    fn plan_pixel_click(
        &mut self,
        application: &str,
        handle: &SnapshotHandle,
        point: (f64, f64),
    ) -> Result<PixelPlan, axon_core::BackendError>;

    /// Resolves a delivery plan for keystrokes aimed at one application.
    ///
    /// Keyboard input names an application rather than an element, so this binds a window without
    /// converting any coordinates. The window is still resolved, verified against the application
    /// the caller named, and revalidated before dispatch: what the contract forbids is a target
    /// *inferred* from an unscoped point, and there is no point here to infer one from.
    fn plan_pixel_keyboard(
        &mut self,
        application: &str,
    ) -> Result<PixelPlan, axon_core::BackendError>;

    /// Revalidates the plan and delivers a click. A revalidation failure returns `Stale` and must
    /// send nothing: a window that moved or an element that is no longer where it was means the
    /// recorded coordinates now name somewhere else.
    fn dispatch_pixel_click(
        &mut self,
        target: &PixelTarget,
    ) -> Result<PixelDispatch, PixelDispatchError>;

    /// Revalidates the plan and delivers keystrokes, under the same rule.
    fn dispatch_pixel_keyboard(
        &mut self,
        target: &PixelTarget,
        intent: KeyboardIntent<'_>,
    ) -> Result<PixelDispatch, PixelDispatchError>;
}

/// Whether a target-bound mechanism exists for one specific action.
#[derive(Clone, Debug, PartialEq)]
pub enum PixelPlan {
    Bound(Box<PixelTarget>),
    /// No target-bound mechanism here. `reason` names the specific obstacle, because a caller told
    /// only "unsupported" cannot tell a GTK 4 window from an unmeasured Qt release from an
    /// application whose window is currently covered by someone else's.
    Unavailable {
        reason: String,
    },
}

impl PixelPlan {
    pub fn unavailable(reason: impl Into<String>) -> Self {
        PixelPlan::Unavailable {
            reason: reason.into(),
        }
    }
}

/// One window, bound to one application, with whatever the action needs to reach it.
#[derive(Clone, Debug, PartialEq)]
pub struct PixelTarget {
    /// The backend's own identity for the owning application: an AT-SPI bus name and object path.
    /// Revalidated before dispatch, because a restarted application owns a different bus name and
    /// a window id the kernel and the X server have both reused is a different window.
    pub application: String,
    pub process_identifier: u32,
    /// The X11 window that receives the events.
    pub window: u32,
    /// The window's origin on screen and its size: the transform itself, kept so it can be both
    /// revalidated and reported.
    pub window_origin: (f64, f64),
    pub window_size: (f64, f64),
    /// What the application declares about itself, and what that signature cleared it for.
    pub toolkit: pixel::Toolkit,
    pub variant: pixel::SendVariant,
    /// The fixture rows that cleared this toolkit, carried so a dispatch result can cite the
    /// measurement that authorized background input into someone's window.
    pub measured_by: &'static str,
    /// The element and the window-relative point its screen coordinates converted to. Present for
    /// a click; absent for keyboard input, which names an application rather than an element and
    /// therefore has no coordinates to convert.
    pub aim: Option<PixelAim>,
}

/// One element, and the point inside the bound window that its resolved geometry converted to.
#[derive(Clone, Debug, PartialEq)]
pub struct PixelAim {
    pub handle: SnapshotHandle,
    pub screen_point: (f64, f64),
    pub window_point: (f64, f64),
}

impl PixelTarget {
    /// The transform reported as evidence rather than implied.
    ///
    /// A dispatch that landed in the wrong place is only diagnosable after the fact if the window
    /// it went to, the arithmetic that chose the point, and the signature that authorized the
    /// whole thing are all on the wire.
    pub fn evidence(&self) -> Value {
        let mut evidence = json!({
            "nativeWindowHandle": format!("0x{:08X}", self.window),
            "windowOrigin": {"x": self.window_origin.0, "y": self.window_origin.1},
            "windowSize": {"width": self.window_size.0, "height": self.window_size.1},
            "toolkit": self.toolkit.name,
            "toolkitVersion": self.toolkit.version,
            "deliveryVariant": self.variant.key(),
            "measuredBy": self.measured_by,
        });
        if let (Some(object), Some(aim)) = (evidence.as_object_mut(), &self.aim) {
            object.insert(
                "windowPoint".into(),
                json!({"x": aim.window_point.0, "y": aim.window_point.1}),
            );
            object.insert("sourceCoordinateSpace".into(), json!("screen"));
        }
        evidence
    }
}

/// What a delivered sequence did, and the evidence that it stayed in the background.
#[derive(Clone, Debug, PartialEq)]
pub struct PixelDispatch {
    /// Whether the whole sequence reached the target's connection.
    ///
    /// Delivered, not acted on, and the gap is wider here than on any other backend. `XSendEvent`
    /// reports success as soon as the X server accepts the request, and every event it carries is
    /// flagged `send_event`, which a toolkit is free to drop in silence. Nothing on this side can
    /// tell acceptance from silence, which is why the acceptance table exists and why dispatch at
    /// this rung is evidence rather than goal success.
    pub complete: bool,
    /// Set when part of the sequence was sent and the rest was not, naming the state the target
    /// may have been left in. A partial dispatch never escalates.
    pub partial: Option<String>,
    /// Observed across the delivery. The frontmost window and the input focus are separate facts
    /// and both are read: the harness caught Qt acting on a background click while asking to be
    /// activated, which moved the input focus on a session with no window manager while
    /// `_NET_ACTIVE_WINDOW` — which only a manager maintains — stood still.
    pub frontmost_unchanged: bool,
    pub input_focus_unchanged: bool,
    pub pointer_unchanged: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum PixelDispatchError {
    /// Revalidation failed between planning and dispatch. Nothing was sent.
    Stale(String),
    Backend(axon_core::BackendError),
}

struct ForegroundDispatch<'candidate, 'target> {
    policy: DeliveryPolicy,
    candidate: &'candidate DeliveryCandidate,
    target: ForegroundTarget<'target>,
    restores_pointer: bool,
    /// The input the body posts, which the transaction holds at the input completion barrier.
    posted: Option<PostedInput<'target>>,
    verification: Value,
    resolution: Option<Resolution>,
}

impl<
    B: PointerTargetVerifier
        + BackgroundPixelInput
        + axon_core::RecordingEvidenceProvider
        + axon_core::ObserverQuiescence,
> Router<B>
{
    pub fn new(backend: B) -> Self {
        Self {
            backend,
            snapshot: None,
            semantic_names: SemanticNameRegistry::default(),
            observation_redaction: Default::default(),
            daemon: Default::default(),
            recorder: None,
        }
    }

    /// Drains whatever the observer has seen into the daemon's recording session.
    ///
    /// Called on `recording.status` and `recording.stop` and nowhere else, which is why the
    /// observer reads its evidence at event time rather than here: an event may have been waiting
    /// since long before this call, and the interface it describes has moved on.
    fn pump_recording(&mut self) -> Result<(), JsonRpcError> {
        let Some(recorder) = self.recorder.as_mut() else {
            return Ok(());
        };
        recorder
            .poll(&mut self.backend, Duration::ZERO)
            .map_err(backend_error)?;
        for group in recorder.take_groups() {
            self.daemon.recording.push_group(group)?;
        }
        Ok(())
    }

    fn dispatch_recording(
        &mut self,
        method: &str,
        params: &Map<String, Value>,
    ) -> Option<Result<Value, JsonRpcError>> {
        Some(match method {
            "recording.start" | "editor.recordFromHere" => {
                // Refuse on capability before the daemon opens a session. The observer seam is the
                // one place that knows whether this process can actually watch input, and asking
                // it first means a denied start never creates a recording it has to abandon.
                if let Err(error) = self.backend.global_input_observer() {
                    return Some(Err(backend_error(error)));
                }
                let started = self.daemon.dispatch(method, params)?;
                match started {
                    Ok(value) => {
                        let scope = self
                            .daemon
                            .recording
                            .status()
                            .scope
                            .expect("active recording has scope");
                        match axon_core::UserActionRecorder::start_with_redaction(
                            &mut self.backend,
                            scope,
                            self.observation_redaction.clone(),
                        ) {
                            Ok(recorder) => {
                                self.recorder = Some(recorder);
                                Ok(value)
                            }
                            Err(error) => {
                                self.daemon.recording.abandon();
                                Err(backend_error(error))
                            }
                        }
                    }
                    Err(error) => Err(error),
                }
            }
            "recording.status" => self.pump_recording().and_then(|_| {
                self.daemon
                    .dispatch(method, params)
                    .expect("recording route")
            }),
            "recording.stop" => {
                if !params.is_empty() {
                    return Some(
                        self.daemon
                            .dispatch(method, params)
                            .expect("recording route"),
                    );
                }
                // Quiesced before the final poll, because that poll is the last one there will
                // be: `UserActionRecorder::finish` flushes and calls the provider's `stop`, and
                // nothing reads from the provider afterwards. This backend enriches behind its
                // listener, so it has not yet produced the events of the last moment or two when
                // this route is reached, and polling first would author a recording that stops
                // short of its own ending.
                self.backend.quiesce_global_input();
                if let Err(error) = self.pump_recording() {
                    let _ = axon_core::GlobalInputObserver::stop(&mut self.backend);
                    self.recorder = None;
                    self.daemon.recording.abandon();
                    Err(error)
                } else if let Some(recorder) = self.recorder.take() {
                    match recorder.finish(&mut self.backend) {
                        Ok(groups) => groups
                            .into_iter()
                            .try_for_each(|group| self.daemon.recording.push_group(group))
                            .and_then(|_| {
                                self.daemon
                                    .dispatch(method, params)
                                    .expect("recording route")
                            }),
                        Err(error) => {
                            self.daemon.recording.abandon();
                            Err(backend_error(error))
                        }
                    }
                } else {
                    self.daemon
                        .dispatch(method, params)
                        .expect("recording route")
                }
            }
            _ => return None,
        })
    }

    fn register_snapshot(
        &mut self,
        snapshot: &Snapshot,
        coverage: SemanticRegistrationCoverage,
    ) -> Vec<axon_core::SemanticElementName> {
        let live_processes = self.backend.live_process_ids().ok();
        self.semantic_names
            .register_with_liveness(snapshot, coverage, |pid| {
                live_processes
                    .as_ref()
                    .is_none_or(|processes| processes.contains(&pid))
            })
    }

    /// The backend this router drives, for the facts a daemon answers outside the tool surface.
    /// `health` is the whole of that today: the session's accessibility switch is a live reading,
    /// not a static capability, so it is asked for at the moment a health request arrives.
    pub fn backend(&self) -> &B {
        &self.backend
    }

    pub fn request(&mut self, request: JsonRpcRequest) -> Option<JsonRpcResponse> {
        let id = request.id.clone()?;
        let context = self.daemon.history.context(&request);
        if matches!(
            context.request.method.as_str(),
            "save"
                | "recording.start"
                | "recording.status"
                | "recording.stop"
                | "editor.recordFromHere"
        ) && context
            .request
            .params
            .as_ref()
            .is_some_and(|params| !params.is_object())
        {
            return Some(JsonRpcResponse::failure(
                id,
                JsonRpcError {
                    code: -32602,
                    message: "Invalid params: expected object".into(),
                    data: Some(json!({"path":"params","reason":"expected object"})),
                },
            ));
        }
        let params = context
            .request
            .params
            .as_ref()
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        let outcome = self
            .dispatch_recording(&context.request.method, &params)
            .or_else(|| self.daemon.dispatch(&context.request.method, &params))
            .unwrap_or_else(|| self.dispatch_tool(&context.request.method, &params));
        let response = match outcome {
            Ok(result) => JsonRpcResponse::success(id, result),
            Err(error) => JsonRpcResponse::failure(id, error),
        };
        self.daemon.history.record_redacted_with_locator(
            &context.request,
            &response,
            &context.session_id,
            |app, name| self.semantic_names.durable_locator(app, name),
            &self.observation_redaction,
        );
        Some(response)
    }

    fn dispatch_tool(
        &mut self,
        method: &str,
        params: &Map<String, Value>,
    ) -> Result<Value, JsonRpcError> {
        if let Some((_, capability)) = EXCLUDED.iter().find(|(tool, _)| *tool == method) {
            return Err(capability_unavailable(
                method,
                capability,
                "not-implemented",
            ));
        }
        // The policy is decoded before the target is resolved and before any backend call, so an
        // unknown value can never reach a native API.
        let policy =
            DeliveryPolicy::from_params(params).map_err(|error| rpc_error(-32602, error))?;
        match method {
            "look" => self.look(params),
            "wait_for_value" => self.wait_for_value(params),
            "wait_for_stability" => self.wait_for_stability(params),
            "find" => {
                let (handle, resolution) = self.resolve(params)?;
                Ok(json!({"handle": handle, "resolution": resolution}))
            }
            "click" => {
                if let Some(location) = params
                    .get("target")
                    .and_then(|target| target.get("location"))
                    .or_else(|| params.get("location"))
                {
                    return self.click_text_location(location.clone(), policy);
                }
                // The target is resolved first, so an absent, malformed, or stale target is a
                // JSON-RPC error. A refusal means the request was well formed and the target
                // resolved, and the daemon declined to act; the two must not be confused.
                let (handle, resolution) = self.resolve(params)?;
                self.dispatch_resolved_click(handle, resolution, policy)
            }
            "type" => {
                // `value` is the sole public spelling. Validate it before resolving the target so
                // private aliases and malformed calls cannot cause native observation.
                let value = required_str(params, "value")?;
                let (handle, resolution) = self.resolve(params)?;
                // Setting an editable value through AT-SPI needs no focus, and taking focus would
                // make this a foreground action wearing a semantic name.
                self.backend
                    .set_value(&handle, value)
                    .map_err(backend_error)?;
                let observed = self.backend.read_value(&handle).map_err(backend_error)?;
                Ok(delivered(
                    json!({"dispatch":{"success":true,"mechanism":"AT-SPI EditableText.SetTextContents"},"verification":{"verified":observed.as_deref()==Some(value),"observed":observed},"resolution":resolution}),
                    policy,
                    DeliveryRung::Semantic,
                ))
            }
            "keyboard" => {
                // The intent is validated before the ladder, so a malformed request is an error
                // rather than a refusal.
                let intent = keyboard_intent(params)?;
                let app = app_query(params);
                // `keyboard` naming no application is explicitly addressed at whatever holds the
                // foreground: nothing to activate, nothing to restore, and nothing to bind a
                // target window to either. Naming one makes it aimed, and both rungs then work
                // from the backend's own identity for that application — not the display name or
                // caller-facing identifier the request carried, which no backend answers with.
                //
                // Resolved before the ladder rather than after it, because the pixel rung needs
                // that identity to bind a window, and a plan has to exist before the ladder can
                // offer the rung or refuse it by name.
                let aimed = app.name.is_some() || app.identifier.is_some();
                let target = if aimed {
                    match self
                        .backend
                        .resolve_application(&app)
                        .map_err(backend_error)?
                    {
                        Some(identity) => Some(identity),
                        // Falling through to the frontmost here would post keystrokes into whatever
                        // the user happens to be working in, having been asked for something else.
                        None => {
                            return Ok(DeliveryOutcome::refusal_result(
                                policy,
                                DeliveryRefusal::new(
                                    DeliveryRefusalReason::TargetIdentityUnavailable,
                                    DeliveryRung::Foreground,
                                    Some(DeliveryCapability::GlobalInput),
                                    "the requested application could not be identified, so no \
                                     window can be bound to it and foreground delivery cannot \
                                     activate and prove it",
                                ),
                            ));
                        }
                    }
                } else {
                    None
                };
                let plan = match &target {
                    Some(identity) => Self::planned(self.backend.plan_pixel_keyboard(identity)),
                    None => PixelPlan::unavailable(NO_KEYBOARD_TARGET),
                };
                let mut ladder =
                    self.global_input_ladder(Capability::KeyboardInput, "XTest keyboard", &plan);
                ladder.push(DeliveryCandidate::unavailable(
                    DeliveryRung::Application,
                    DeliveryCapability::BackgroundPixelInput,
                    "process-targeted keyboard input",
                    DeliveryRefusalReason::BackgroundPixelUnsupported,
                    NO_APPLICATION_KEYBOARD,
                ));
                let Some(candidate) = self.selected(&ladder, policy) else {
                    return Ok(self.refusal(&ladder, policy));
                };
                let verification = json!({
                    "verified": false,
                    "reason": "keyboard input has no declared postcondition",
                });
                if candidate.rung == DeliveryRung::Pixel {
                    let PixelPlan::Bound(bound) = plan else {
                        unreachable!("the pixel rung is only offered for a bound plan")
                    };
                    return self.dispatch_pixel(
                        policy,
                        &candidate,
                        &bound,
                        // Keystrokes never touch the pointer, so its position around this dispatch
                        // is the desktop's business and not a promise this rung made.
                        PointerContract::Observed,
                        verification,
                        move |backend, bound| backend.dispatch_pixel_keyboard(bound, intent),
                    );
                }
                self.foreground_dispatch(
                    ForegroundDispatch {
                        policy,
                        candidate: &candidate,
                        target: target
                            .as_deref()
                            .map_or(ForegroundTarget::Frontmost, ForegroundTarget::Application),
                        // Keyboard input never touches the cursor, and capturing a pointer it does
                        // not move would report a restoration that never happened.
                        restores_pointer: false,
                        posted: Some(PostedInput::from(intent)),
                        verification,
                        resolution: None,
                    },
                    move |backend| backend.keyboard(&app, intent),
                )
            }
            "drag" => {
                let ladder = self.global_input_ladder(
                    Capability::PointerInput,
                    "XTest pointer",
                    &PixelPlan::unavailable(NO_DRAG_PIXEL),
                );
                // Drag has no semantic rung at all, so a refusal here is the whole answer.
                if self.selected(&ladder, policy).is_none() {
                    return Ok(self.refusal(&ladder, policy));
                }
                Err(rpc_error(
                    -32004,
                    "tool drag requires unavailable capability PointerDrag",
                ))
            }
            "invoke" => {
                // The action name is distinct from target.name and is required by the canonical
                // schema. Check it before target resolution or any backend work.
                let action = required_str(params, "name")?;
                let (handle, resolution) = self.resolve(params)?;
                self.backend
                    .invoke(&handle, action)
                    .map_err(backend_error)?;
                Ok(delivered(
                    json!({"dispatch":{"success":true,"mechanism":"AT-SPI Action.DoAction","action":action},"verification":{"verified":false,"reason":"invoke has no declared postcondition"},"resolution":resolution}),
                    policy,
                    DeliveryRung::Semantic,
                ))
            }
            "run" => self.run_axn(params),
            _ => Err(rpc_error(-32601, format!("unknown method {method}"))),
        }
    }

    fn click_text_location(
        &mut self,
        value: Value,
        policy: DeliveryPolicy,
    ) -> Result<Value, JsonRpcError> {
        let target: TextLocationTarget =
            serde_json::from_value(value).map_err(|error| rpc_error(-32602, error.to_string()))?;
        if target.app.is_empty() {
            return Err(rpc_error(-32602, "location app must not be empty"));
        }
        let app = app_query_from_parts(Some(&target.app), None);
        let snapshot = self.backend.capture(&app).map_err(backend_error)?;
        let initial = TextLocationResolver::resolve(&target, &snapshot, &[]);
        // Set only when the resolution came from recognized text, because only then are the
        // coordinates relative to a photographed window rather than to the accessibility tree.
        let mut source_window = None;
        let resolution = if target.source == TextLocationSource::Screenshot
            || (target.source == TextLocationSource::Auto
                && initial.status == ResolutionStatus::Missing)
        {
            let visual = self
                .backend
                .capture_visuals(&app, false, true)
                .map_err(backend_error)?;
            source_window = visual.source_window;
            TextLocationResolver::resolve(&target, &snapshot, &visual.recognized_text)
        } else {
            initial
        };
        let candidate = resolution.best.as_ref().ok_or_else(|| {
            rpc_error(
                -32001,
                format!("text location resolution was {:?}", resolution.status),
            )
        })?;
        if let Some(handle) = candidate.handle.clone() {
            self.snapshot = Some(snapshot);
            return self.dispatch_resolved_click(
                handle,
                Resolution {
                    status: resolution.status,
                    snapshot_id: resolution.snapshot_id.clone(),
                    confidence: Confidence::High,
                    best: None,
                    candidates: Vec::new(),
                },
                policy,
            );
        }
        let point = (candidate.point.x, candidate.point.y);
        let identity = self
            .backend
            .resolve_application(&app)
            .map_err(backend_error)?
            .ok_or_else(|| {
                rpc_error(-32003, "the recognized application is no longer available")
            })?;
        let ladder = self.global_input_ladder(
            Capability::PointerInput,
            "XTest pointer",
            &PixelPlan::unavailable(
                "OCR coordinates have no AT-SPI handle for target-bound background delivery",
            ),
        );
        let Some(selected) = self.selected(&ladder, policy) else {
            return Ok(self.refusal(&ladder, policy));
        };
        // Freshness is checked after selection, so the planner still decides before anything
        // happens and a target that moved under the request stays a stale-target error rather than
        // becoming a delivery refusal. Until here nothing native has run.
        if let Some(stale) = self.ocr_bounds_failure(source_window, candidate.frame, point)? {
            return Err(rpc_error(-32003, stale));
        }
        self.snapshot = Some(snapshot);
        self.foreground_dispatch(ForegroundDispatch { policy, candidate: &selected, target: ForegroundTarget::Application(&identity), restores_pointer: true, posted: Some(PostedInput::Click), verification: json!({"verified":false,"reason":"OCR click has no declared postcondition"}), resolution: None }, |backend| backend.pointer_click(point))
            .map(|mut result| { if let Some(object)=result.as_object_mut(){object.insert("resolution".into(),json!(resolution));} result })
    }

    /// Why an OCR-resolved point must not be dispatched, or `None` when it still lands where the
    /// text was recognized.
    ///
    /// The coordinates come from a capture, and a bare screen point cannot say that the window
    /// underneath it has since moved, resized, or closed — by dispatch time the same numbers can
    /// name a different application's territory. AT-SPI has no portable point-to-element lookup, so
    /// this is a freshness check against the target's own windows rather than a hit test: it says
    /// nothing about what is stacked above them.
    ///
    /// A window whose rectangle cannot be read is not counted either way. An unanswered query is
    /// not evidence that the point is wrong, and refusing on it would ground a working click on a
    /// transient accessibility fault.
    fn ocr_bounds_failure(
        &mut self,
        source: Option<SourceWindow>,
        recognized: axon_core::Rect,
        point: (f64, f64),
    ) -> Result<Option<String>, JsonRpcError> {
        // The window the text was read from, by the identity capture recorded — not by asking which
        // window contains the point now. That question has the wrong answer exactly when it matters:
        // two windows of one application overlapping, the photographed one moved away, and another
        // sitting over the stale coordinates.
        let Some(source) = source else {
            return Ok(Some(format!(
                "OCR click cannot be validated: the capture did not report which window the text \
                 was recognized in. The text was recognized at {}, and the resolved point is {}",
                describe_rect(recognized),
                describe_point(point)
            )));
        };
        let Some(live) = self.backend.window_rect(source.id).map_err(backend_error)? else {
            // The window server did not answer. That is not evidence the point is wrong, and
            // refusing on it would ground a working click on a transient fault.
            return Ok(None);
        };
        if live.is_close(&source.frame, WINDOW_IDENTITY_TOLERANCE) && live.contains(point) {
            return Ok(None);
        }
        Ok(Some(format!(
            "OCR click target moved before dispatch: the text was recognized at {} in a window at \
             {}, the resolved point is {}, and that window is now at {}",
            describe_rect(recognized),
            describe_rect(source.frame),
            describe_point(point),
            describe_rect(live)
        )))
    }

    fn dispatch_resolved_click(
        &mut self,
        handle: SnapshotHandle,
        resolution: Resolution,
        policy: DeliveryPolicy,
    ) -> Result<Value, JsonRpcError> {
        let point = self.node_center(&handle)?;
        // Planning is pure inspection, so it happens before the ladder decides. The
        // planner may discard this plan and refuse, and by then nothing native may have
        // happened.
        let plan = match self.resolved_application() {
            Some(application) => {
                Self::planned(self.backend.plan_pixel_click(&application, &handle, point))
            }
            None => PixelPlan::unavailable(NO_RESOLVED_APPLICATION),
        };
        let ladder = self.global_input_ladder(Capability::PointerInput, "XTest pointer", &plan);
        let Some(candidate) = self.selected(&ladder, policy) else {
            return Ok(self.refusal(&ladder, policy));
        };
        let verification = json!({"verified":false,"reason":"click has no declared postcondition"});
        if candidate.rung == DeliveryRung::Pixel {
            let PixelPlan::Bound(target) = plan else {
                unreachable!("the pixel rung is only offered for a bound plan")
            };
            // The plan's own revalidation runs inside the dispatch, immediately before
            // anything is sent, and re-reads both the element and the window. Asking the
            // freshness check below for the same fact first would only widen the gap
            // between what was checked and what was delivered into.
            let mut result = self.dispatch_pixel(
                policy,
                &candidate,
                &target,
                PointerContract::Asserted,
                verification,
                |backend, target| backend.dispatch_pixel_click(target),
            )?;
            if let Some(object) = result.as_object_mut() {
                object.insert("resolution".into(), json!(resolution));
            }
            return Ok(result);
        }
        if !self
            .backend
            .verify_pointer_target(&handle, point)
            .map_err(backend_error)?
        {
            return Err(rpc_error(
                -32003,
                "click target moved, was destroyed, or no longer matches the resolved \
                 element",
            ));
        }
        let Some(application) = self.resolved_application() else {
            return Ok(DeliveryOutcome::refusal_result(
                policy,
                DeliveryRefusal::new(
                    DeliveryRefusalReason::TargetIdentityUnavailable,
                    DeliveryRung::Foreground,
                    Some(DeliveryCapability::GlobalInput),
                    "the resolved target's owning application could not be identified, so \
                     foreground delivery cannot activate and prove it",
                ),
            ));
        };
        self.foreground_dispatch(
            ForegroundDispatch {
                policy,
                candidate: &candidate,
                target: ForegroundTarget::Application(&application),
                // A pointer click moves the real cursor, so the transaction puts it back.
                restores_pointer: true,
                posted: Some(PostedInput::Click),
                verification,
                resolution: Some(resolution),
            },
            |backend| backend.pointer_click(point),
        )
    }

    /// The ladder for an action that can only travel as input: no semantic rung, a pixel rung the
    /// backend answers for per target, and a foreground rung only where the runtime has one.
    fn global_input_ladder(
        &self,
        capability: Capability,
        mechanism: &str,
        plan: &PixelPlan,
    ) -> Vec<DeliveryCandidate> {
        vec![
            match plan {
                PixelPlan::Bound(_) => DeliveryCandidate::available(
                    DeliveryRung::Pixel,
                    DeliveryCapability::BackgroundPixelInput,
                    PIXEL_MECHANISM,
                ),
                // The plan's own reason travels intact, which is the whole point of building one
                // before the ladder: a caller is owed the name of the toolkit that refused, not a
                // flat "unsupported" that hides whether re-measuring would change the answer.
                PixelPlan::Unavailable { reason } => DeliveryCandidate::unavailable(
                    DeliveryRung::Pixel,
                    DeliveryCapability::BackgroundPixelInput,
                    PIXEL_MECHANISM,
                    DeliveryRefusalReason::BackgroundPixelUnsupported,
                    reason.clone(),
                ),
            },
            match self
                .capability_restriction(capability)
                .or_else(|| self.foreground_transaction_restriction())
            {
                None => DeliveryCandidate::available(
                    DeliveryRung::Foreground,
                    DeliveryCapability::GlobalInput,
                    mechanism,
                ),
                Some(reason) => DeliveryCandidate::unavailable(
                    DeliveryRung::Foreground,
                    DeliveryCapability::GlobalInput,
                    mechanism,
                    DeliveryRefusalReason::NoDeliveryCandidate,
                    reason,
                ),
            },
        ]
    }

    /// Asks the backend to bind a target, turning an operational failure into an unavailable plan.
    ///
    /// A pixel rung that could not be planned must not take down an action that could still have
    /// travelled the foreground rung. The backend already answers every obstacle it can name as an
    /// `Unavailable` plan; this is for the calls underneath that simply failed — a bus timeout, an
    /// X server that dropped the connection — which are still an honest reason this rung is not
    /// available for this action right now.
    fn planned(plan: Result<PixelPlan, axon_core::BackendError>) -> PixelPlan {
        plan.unwrap_or_else(|error| {
            PixelPlan::unavailable(format!(
                "the target-bound delivery path could not be planned: {error}"
            ))
        })
    }

    /// Sends one bound sequence to one verified window, and reports what that proved.
    fn dispatch_pixel(
        &mut self,
        policy: DeliveryPolicy,
        candidate: &DeliveryCandidate,
        target: &PixelTarget,
        pointer: PointerContract,
        verification: Value,
        deliver: impl FnOnce(&mut B, &PixelTarget) -> Result<PixelDispatch, PixelDispatchError>,
    ) -> Result<Value, JsonRpcError> {
        let dispatch = match deliver(&mut self.backend, target) {
            Ok(dispatch) => dispatch,
            // Revalidation failed, so nothing was sent and the plan now names somewhere else.
            // That is the same stale target a moved element produces, and it reads the same way.
            Err(PixelDispatchError::Stale(reason)) => return Err(rpc_error(-32003, reason)),
            Err(PixelDispatchError::Backend(error)) => return Err(backend_error(error)),
        };
        // This rung is defined by what it does not do. A dispatch that changed the foreground or
        // moved the real pointer was not background delivery, whatever it managed to deliver, so
        // these gate success as well as being reported — each one held against a dispatch that
        // could have caused it. Keystrokes touch no pointing device, so the pointer clause would
        // only ever catch the person at the machine using their mouse, and `PointerContract` is
        // what keeps that from being reported as a broken promise.
        let mut problems = Vec::new();
        if let Some(partial) = &dispatch.partial {
            problems.push(partial.clone());
        }
        if !dispatch.frontmost_unchanged {
            problems.push("the frontmost window changed across the dispatch".to_string());
        }
        if !dispatch.input_focus_unchanged {
            problems.push("the X input focus moved across the dispatch".to_string());
        }
        if pointer.is_asserted() && !dispatch.pointer_unchanged {
            problems.push("the real pointer moved across the dispatch".to_string());
        }
        // Mechanism acceptance and goal success are kept apart because at this rung the gap between
        // them is the whole problem. A completed send proves the events reached the target's
        // connection; every one of them carries `send_event`, and a toolkit that drops them does so
        // in silence that nothing on this side can distinguish from delivery. Collapsing the two
        // would hollow out the acceptance table's own defence: a future Chromium that began
        // filtering these events would produce an accepted send, intact invariants, and a report
        // that the caller's click had worked.
        let mut result = json!({
            "success": goal_success(&verification, dispatch.complete && problems.is_empty()),
            "dispatch": {"success": dispatch.complete, "mechanism": candidate.mechanism},
            "verification": verification,
            "backgroundDelivery": {
                "targetApplication": target.application,
                "targetProcessIdentifier": target.process_identifier,
                "frontmostAppUnchanged": dispatch.frontmost_unchanged,
                "inputFocusUnchanged": dispatch.input_focus_unchanged,
                "pointerUnchanged": dispatch.pointer_unchanged,
                // Whether that reading is a promise this dispatch made or an observation of the
                // desktop it ran on.
                "pointerAsserted": pointer.is_asserted(),
            },
            "targetWindow": target.evidence(),
        });
        let object = result
            .as_object_mut()
            .expect("a JSON object literal is an object");
        if !problems.is_empty() {
            object.insert("message".into(), json!(problems.join("; ")));
        }
        DeliveryOutcome {
            policy,
            delivery: Some(DeliveryRung::Pixel),
            dispatch_success: dispatch.complete,
            refusal: None,
        }
        .merge_into(object);
        Ok(result)
    }

    /// The foreground rung requires a backend to capture the foreground, activate the target, and
    /// prove that activation before dispatch. The hand-back is always attempted and reported, but
    /// a backend that cannot provide the activation proof does not get to offer this rung.
    fn foreground_transaction_restriction(&self) -> Option<String> {
        if self.backend.supports_foreground_transaction() {
            return None;
        }
        Some(NO_FOREGROUND_TRANSACTION.to_string())
    }

    /// The health-v1 runtime overlay, consulted by the same decision that dispatches. `None` means
    /// the capability is usable; `Some` carries the reason it is not.
    fn capability_restriction(&self, capability: Capability) -> Option<String> {
        let Ok(capabilities) = self.backend.capabilities() else {
            return Some(format!(
                "{} is unavailable: backend capabilities could not be read",
                capability.key()
            ));
        };
        match capabilities
            .iter()
            .find(|info| info.capability == capability)
        {
            Some(info) if info.usable => None,
            Some(info) => {
                Some(info.restriction.clone().unwrap_or_else(|| {
                    format!("{} is not usable in this session", capability.key())
                }))
            }
            None => Some(format!(
                "{} is not available on this backend",
                capability.key()
            )),
        }
    }

    /// Dispatches one action at the selected rung, inside a foreground transaction when the rung is
    /// the foreground one.
    fn foreground_dispatch(
        &mut self,
        request: ForegroundDispatch<'_, '_>,
        body: impl FnOnce(&mut B) -> Result<(), axon_core::BackendError>,
    ) -> Result<Value, JsonRpcError> {
        let dispatch = dispatch_in_foreground(
            &mut self.backend,
            request.target,
            request.restores_pointer,
            request.posted,
            body,
        );
        if let Some(refusal) = dispatch.refusal {
            let mut result = DeliveryOutcome::refusal_result(request.policy, refusal);
            if let Some(object) = result.as_object_mut() {
                object.insert("foreground".into(), json!(dispatch.cleanup));
            }
            return Ok(result);
        }
        if let Err(error) = dispatch.value.expect("a proved activation dispatches") {
            // The transaction activated and then handed the session back around this failure, so
            // its cleanup evidence is the only record of what happened to the user's foreground.
            // It rides on the error rather than being dropped.
            let mut failure = backend_error(error);
            failure.data = Some(json!({ "foreground": dispatch.cleanup }));
            return Err(failure);
        }

        let mut result = json!({
            // This rung promises proved activation and exactly one dispatch. The hand-back remains
            // reported cleanup evidence, while verification proves whether the target acted.
            "success": goal_success(&request.verification, dispatch.cleanup.activation_proved),
            "dispatch": {"success": true, "mechanism": request.candidate.mechanism},
            "verification": request.verification,
            "foreground": dispatch.cleanup,
        });
        if let (Some(object), Some(resolution)) = (result.as_object_mut(), request.resolution) {
            object.insert("resolution".into(), json!(resolution));
        }
        if let (Some(object), Some(settlement)) = (result.as_object_mut(), dispatch.settlement) {
            object.insert("inputSettlement".into(), json!(settlement));
        }
        Ok(delivered(result, request.policy, request.candidate.rung))
    }

    /// The stable identity of the application that owns the currently resolved target.
    ///
    /// Foreground delivery has to activate the application the *target* belongs to, not whichever
    /// app string the request happened to carry. A handle-only request carries no app string at
    /// all, and treating that as "already frontmost" would dispatch global input with no
    /// activation and no proof — the exact bug this contract exists to close.
    fn resolved_application(&self) -> Option<String> {
        let app = &self.snapshot.as_ref()?.app;
        app.identifier
            .as_deref()
            .or(Some(app.name.as_str()))
            .filter(|identity| !identity.is_empty())
            .map(str::to_owned)
    }

    fn selected(
        &self,
        ladder: &[DeliveryCandidate],
        policy: DeliveryPolicy,
    ) -> Option<DeliveryCandidate> {
        match select_delivery(ladder, policy, None) {
            DeliverySelection::Candidate(candidate) => Some(candidate),
            DeliverySelection::Refusal(_) => None,
        }
    }

    fn refusal(&self, ladder: &[DeliveryCandidate], policy: DeliveryPolicy) -> Value {
        match select_delivery(ladder, policy, None) {
            DeliverySelection::Refusal(refusal) => DeliveryOutcome::refusal_result(policy, refusal),
            DeliverySelection::Candidate(_) => Value::Null,
        }
    }

    fn look(&mut self, params: &Map<String, Value>) -> Result<Value, JsonRpcError> {
        let request =
            axon_core::LookRequest::decode(params).map_err(|e| rpc_error(-32602, e.to_string()))?;
        match request.mode.clone() {
            axon_core::LookMode::AppList { all } => {
                if all {
                    return Err(rpc_error(
                        -32602,
                        "all-process application listing is unavailable on this backend",
                    ));
                }
                Ok(application_enumeration(
                    self.backend
                        .enumerate_applications()
                        .map_err(backend_error)?,
                ))
            }
            axon_core::LookMode::ChildPage {
                target,
                offset,
                limit,
                direct,
            } => {
                let context = match self.semantic_names.select(&target) {
                    SemanticSelection::Selected(context) => context,
                    SemanticSelection::Missing { target } => {
                        return Err(JsonRpcError {
                            code: -32002,
                            message: format!(
                                "semantic name not found: {} / {}",
                                target.app, target.name
                            ),
                            data: Some(json!({"status":"missing","query":target})),
                        });
                    }
                    SemanticSelection::Ambiguous { target, candidates } => {
                        return Err(JsonRpcError {
                            code: -32002,
                            message: format!(
                                "semantic name is ambiguous: {} / {}",
                                target.app, target.name
                            ),
                            data: Some(
                                json!({"status":"ambiguous","query":target,"candidates":candidates}),
                            ),
                        });
                    }
                };
                let recorded = context.recorded_handle().ok_or_else(|| {
                    rpc_error(
                        -32002,
                        "semantic target has no live retained capture; call look for its app first",
                    )
                })?;
                let page_request = axon_core::ChildPageRequest {
                    offset,
                    limit,
                    include_descendants: !direct,
                };
                let cached_page = if self
                    .backend
                    .retains_handle(recorded)
                    .map_err(backend_error)?
                {
                    match self.backend.capture_child_page(recorded, page_request) {
                        Ok(page) => Some(page),
                        Err(axon_core::BackendError::StaleHandle { .. }) => None,
                        Err(error) => return Err(backend_error(error)),
                    }
                } else {
                    None
                };
                let page = match cached_page {
                    Some(page) => page,
                    None => {
                        let (handle, _) = self.resolve(params)?;
                        self.backend
                            .capture_child_page(&handle, page_request)
                            .map_err(|error| match error {
                                axon_core::BackendError::StaleHandle { .. } => JsonRpcError {
                                    code: -32002,
                                    message: format!(
                                        "semantic name not found: {} / {}",
                                        target.app, target.name
                                    ),
                                    data: Some(json!({"status":"missing","query":target})),
                                },
                                error => backend_error(error),
                            })?
                    }
                };
                let mut parent = page.parent.clone();
                parent.children = page.children.clone();
                let snapshot = Snapshot {
                    id: page.snapshot.clone(),
                    app: axon_core::Application {
                        name: context.app_name().to_owned(),
                        process_id: context.process_id(),
                        identifier: context.app_identifier().map(str::to_owned),
                        menu_bars: Vec::new(),
                        windows: vec![axon_core::Window {
                            title: None,
                            root: parent,
                        }],
                    },
                };
                let names =
                    self.register_snapshot(&snapshot, SemanticRegistrationCoverage::Partial);
                let rendered = axon_core::render_semantic_names(&snapshot, &names);
                self.snapshot = Some(snapshot);
                Ok(json!({
                    "children": axon_core::format_child_page(
                        &page,
                        &target,
                        &rendered,
                        &request.display,
                    )
                }))
            }
            axon_core::LookMode::ChangeCheck { .. } => Err(rpc_error(
                -32602,
                "since change checks are unavailable on this backend",
            )),
            axon_core::LookMode::FullApp { app, child_depth } => {
                let snapshot = self
                    .backend
                    .capture_bounded(&app, axon_core::CaptureBounds { child_depth })
                    .map_err(backend_error)?;
                let coverage = SemanticRegistrationCoverage::for_capture(&snapshot, child_depth);
                let names = self.register_snapshot(&snapshot, coverage);
                let rendered = axon_core::render_semantic_names(&snapshot, &names);
                let mut value = axon_core::format_snapshot(&rendered, &request.display);
                let screenshot_requested = axon_core::screenshot_requested(
                    request.screenshot,
                    axon_core::LookObservationKind::FullApp,
                );
                if screenshot_requested || request.screen_text {
                    let object = if request.display.format == axon_core::LookFormat::Debug {
                        value.get_mut("observation").and_then(Value::as_object_mut)
                    } else {
                        value.as_object_mut()
                    }
                    .expect("observation object");
                    match self.backend.capture_visuals(
                        &app,
                        screenshot_requested,
                        request.screen_text,
                    ) {
                        Ok(visual) => {
                            if let Some(s) = visual.screenshot {
                                object.insert("screenshot".into(),json!({"mediaType":s.media_type,"base64Data":base64::Engine::encode(&base64::engine::general_purpose::STANDARD,&s.bytes),"width":s.width,"height":s.height}));
                            }
                            if request.screen_text {
                                object.insert(
                                    "screenText".into(),
                                    axon_core::format_screen_text(
                                        &visual.recognized_text,
                                        request.display.frames,
                                        &self.observation_redaction,
                                    ),
                                );
                            }
                        }
                        Err(e) => {
                            if request.screen_text {
                                let unavailable =
                                    axon_core::ScreenshotUnavailable::from_backend_error(e);
                                if screenshot_requested {
                                    object.insert(
                                        "screenshotUnavailable".into(),
                                        serde_json::to_value(&unavailable)
                                            .map_err(internal_error)?,
                                    );
                                }
                                object.insert(
                                    "screenTextUnavailable".into(),
                                    serde_json::to_value(unavailable).map_err(internal_error)?,
                                );
                            } else {
                                object.insert(
                                    "screenshotUnavailable".into(),
                                    serde_json::to_value(
                                        axon_core::ScreenshotUnavailable::from_backend_error(e),
                                    )
                                    .map_err(internal_error)?,
                                );
                            }
                        }
                    }
                }
                self.snapshot = Some(snapshot);
                Ok(value)
            }
        }
    }

    fn wait_for_value(&mut self, params: &Map<String, Value>) -> Result<Value, JsonRpcError> {
        let predicates = ["contains", "equals", "matches"]
            .into_iter()
            .filter_map(|key| {
                params
                    .get(key)
                    .and_then(Value::as_str)
                    .map(|value| (key, value))
            })
            .collect::<Vec<_>>();
        if predicates.len() != 1 || predicates[0].1.is_empty() {
            return Err(rpc_error(
                -32602,
                "wait_for_value requires exactly one non-empty contains, equals, or matches predicate",
            ));
        }
        let (predicate_kind, predicate_value) = predicates[0];
        let regex = (predicate_kind == "matches")
            .then(|| {
                regex::Regex::new(predicate_value)
                    .map_err(|error| rpc_error(-32602, error.to_string()))
            })
            .transpose()?;
        let predicate = json!({predicate_kind: predicate_value});
        let timeout = bounded_ms(params, "timeoutMs", 5_000, 0, 60_000)?;
        let interval = bounded_ms(
            params,
            "intervalMs",
            100,
            10,
            timeout.as_millis().max(100) as u64,
        )?;
        let started = Instant::now();
        let mut last_observed = None;
        let mut last_resolution = None;
        loop {
            match self.resolve(params) {
                Ok((handle, resolution)) => {
                    last_resolution = Some(resolution.clone());
                    let observed = self.readable_state(&handle)?;
                    last_observed = Some(observed.clone());
                    let matched = ["value", "title", "description", "identifier", "help"]
                        .into_iter()
                        .find_map(|field| {
                            observed
                                .get(field)
                                .and_then(Value::as_str)
                                .filter(|value| match predicate_kind {
                                    "equals" => *value == predicate_value,
                                    "contains" => value
                                        .to_lowercase()
                                        .contains(&predicate_value.to_lowercase()),
                                    "matches" => {
                                        regex.as_ref().is_some_and(|regex| regex.is_match(value))
                                    }
                                    _ => false,
                                })
                                .map(|value| json!({"field":field,"value":value}))
                        });
                    if let Some(matched) = matched {
                        return Ok(
                            json!({"wait":{"success":true,"status":"satisfied","predicate":predicate,"elapsedMs":started.elapsed().as_millis(),"matched":matched,"lastObserved":observed,"resolution":resolution,"message":"wait_for_value predicate satisfied"}}),
                        );
                    }
                }
                Err(error) if error.code == -32002 => {}
                Err(error) => return Err(error),
            }
            if started.elapsed() >= timeout {
                let status = if last_observed
                    .as_ref()
                    .is_some_and(|state| !state.is_empty())
                {
                    "predicate_timeout"
                } else {
                    "target_unresolved_timeout"
                };
                return Ok(
                    json!({"wait":{"success":false,"status":status,"predicate":predicate,"elapsedMs":started.elapsed().as_millis(),"matched":null,"lastObserved":last_observed,"resolution":last_resolution,"message":if status == "predicate_timeout" {"wait_for_value timed out before the predicate matched"} else {"wait_for_value timed out before the target resolved uniquely"}}}),
                );
            }
            thread::sleep(interval.min(timeout.saturating_sub(started.elapsed())));
        }
    }

    fn wait_for_stability(&mut self, params: &Map<String, Value>) -> Result<Value, JsonRpcError> {
        let app = app_query(params);
        if app.name.is_none() && app.identifier.is_none() {
            return Err(rpc_error(-32602, "wait_for_stability requires app"));
        }
        let timeout = bounded_ms(params, "timeoutMs", 5_000, 0, 60_000)?;
        let interval = bounded_ms(
            params,
            "intervalMs",
            100,
            10,
            timeout.as_millis().max(100) as u64,
        )?;
        let stable_for = bounded_ms(params, "stableMs", 300, 0, 10_000)?;
        let condition = match params.get("condition") {
            None | Some(Value::Null) => "stable",
            Some(Value::String(condition)) => condition.as_str(),
            Some(_) => return Err(rpc_error(-32602, "condition must be a string")),
        };
        if !matches!(condition, "stable" | "changed") {
            return Err(rpc_error(-32602, "condition must be stable or changed"));
        }
        let started = Instant::now();
        let first = self.backend.capture(&app).map_err(backend_error)?;
        let coverage = SemanticRegistrationCoverage::for_capture(&first, None);
        let first_names = self.register_snapshot(&first, coverage);
        if params
            .get(axon_core::SINGLE_STABILITY_CAPTURE)
            .and_then(Value::as_bool)
            == Some(true)
        {
            return Ok(
                json!({"wait":{"success":false,"status":"polling","condition":condition,"elapsedMs":started.elapsed().as_millis(),"stableMs":0,"snapshot":first}}),
            );
        }
        let mut last = first.clone();
        let mut last_names = first_names.clone();
        let mut stable_since = Instant::now();
        loop {
            let snapshot = self.backend.capture(&app).map_err(backend_error)?;
            let coverage = SemanticRegistrationCoverage::for_capture(&snapshot, None);
            let names = self.register_snapshot(&snapshot, coverage);
            let changed_from_last = !matches!(
                classify_semantic_diff(
                    &last,
                    &last_names,
                    &snapshot,
                    &names,
                    DiffPolicy::default()
                )
                .map_err(|error| rpc_error(-32603, error.to_string()))?,
                axon_core::DiffClassification::Unchanged
            );
            if changed_from_last {
                last = snapshot.clone();
                last_names = names.clone();
                stable_since = Instant::now();
            }
            let satisfied = if condition == "changed" {
                !matches!(
                    classify_semantic_diff(
                        &first,
                        &first_names,
                        &snapshot,
                        &names,
                        DiffPolicy::default()
                    )
                    .map_err(|error| rpc_error(-32603, error.to_string()))?,
                    axon_core::DiffClassification::Unchanged
                )
            } else {
                stable_since.elapsed() >= stable_for
            };
            if satisfied || started.elapsed() >= timeout {
                return Ok(
                    json!({"wait":{"success":satisfied,"status":if satisfied {"satisfied"} else {"timeout"},"condition":condition,"elapsedMs":started.elapsed().as_millis(),"stableMs":stable_since.elapsed().as_millis(),"snapshot":snapshot}}),
                );
            }
            thread::sleep(interval.min(timeout.saturating_sub(started.elapsed())));
        }
    }

    fn resolve(
        &mut self,
        params: &Map<String, Value>,
    ) -> Result<(SnapshotHandle, axon_core::Resolution), JsonRpcError> {
        #[cfg(test)]
        if params
            .get("target")
            .and_then(Value::as_object)
            .is_some_and(|target| target.contains_key("x") && target.contains_key("y"))
        {
            let snapshot = self
                .snapshot
                .as_ref()
                .ok_or_else(|| rpc_error(-32002, "no active snapshot; call look first"))?;
            let handle = snapshot.handle(0);
            let node = self.node(&handle)?;
            let candidate = axon_core::Candidate {
                index: 0,
                handle: handle.clone(),
                role: node.role.clone(),
                title: node.title.clone(),
                frame: node.frame,
                score: 0,
                reasons: vec!["explicit point intent".into()],
            };
            return Ok((
                handle,
                Resolution {
                    status: axon_core::ResolutionStatus::Unique,
                    snapshot_id: snapshot.id.clone(),
                    confidence: axon_core::Confidence::High,
                    best: Some(candidate.clone()),
                    candidates: vec![candidate],
                },
            ));
        }
        let target: axon_core::WireElementTarget =
            serde_json::from_value(params.get("target").cloned().unwrap_or(Value::Null))
                .map_err(|_| rpc_error(-32602, axon_core::SEMANTIC_TARGET_GUIDANCE))?;
        let target = target
            .validate()
            .map_err(|error| rpc_error(-32602, error.to_string()))?;
        let context = match self.semantic_names.select(&target) {
            SemanticSelection::Selected(context) => context,
            SemanticSelection::Missing { target } => {
                return Err(JsonRpcError {
                    code: -32002,
                    message: format!("semantic name not found: {} / {}", target.app, target.name),
                    data: Some(json!({"status":"missing","query":target})),
                });
            }
            SemanticSelection::Ambiguous { target, candidates } => {
                return Err(JsonRpcError {
                    code: -32002,
                    message: format!(
                        "semantic name is ambiguous: {} / {}",
                        target.app, target.name
                    ),
                    data: Some(
                        json!({"status":"ambiguous","query":target,"candidates":candidates}),
                    ),
                });
            }
        };
        let live = self
            .backend
            .capture(&AppQuery {
                process_id: context.process_id(),
                name: context.process_id().is_none().then(|| target.app.clone()),
                identifier: None,
            })
            .map_err(backend_error)?;
        let lookup = context.resolve(&live);
        self.snapshot = Some(live);
        lookup.into_rpc_result()
    }

    fn readable_state(&self, handle: &SnapshotHandle) -> Result<Map<String, Value>, JsonRpcError> {
        let node = self.node(handle)?;
        let mut state = Map::new();
        for (field, value) in [
            ("title", node.title.as_ref().or(node.name.as_ref())),
            ("description", node.description.as_ref()),
            ("identifier", node.identifier.as_ref()),
        ] {
            if let Some(value) = value.filter(|value| !value.is_empty()) {
                state.insert(field.into(), Value::String(value.clone()));
            }
        }
        if let Some(value) = self.backend.read_value(handle).map_err(backend_error)?
            && !value.is_empty()
        {
            state.insert("value".into(), Value::String(value));
        } else if let Some(value) = node.value.as_ref().filter(|value| !value.is_empty()) {
            state.insert("value".into(), Value::String(value.clone()));
        }
        Ok(state)
    }

    fn node_center(&self, handle: &SnapshotHandle) -> Result<(f64, f64), JsonRpcError> {
        let node = self.node(handle)?;
        let r = node
            .frame
            .ok_or_else(|| rpc_error(-32003, "target has no actionable frame"))?;
        Ok((r.x + r.width / 2.0, r.y + r.height / 2.0))
    }

    fn node(&self, handle: &SnapshotHandle) -> Result<&axon_core::Node, JsonRpcError> {
        let snapshot = self
            .snapshot
            .as_ref()
            .ok_or_else(|| rpc_error(-32002, "no active snapshot"))?;
        let index = snapshot
            .index_for_handle(handle)
            .map_err(|e| rpc_error(-32002, e.to_string()))?;
        flattened(snapshot)
            .nth(index)
            .ok_or_else(|| rpc_error(-32002, "handle index is outside snapshot"))
    }

    fn run_axn(&mut self, params: &Map<String, Value>) -> Result<Value, JsonRpcError> {
        let prepared = prepare_run(params).map_err(|e| rpc_error(-32602, e.to_string()))?;
        let mut runner = AxnRunner::new(self);
        if let Some(healed_path) = prepared.healed_path {
            runner = runner.with_healed_output(prepared.source_path.clone(), healed_path);
        }
        let result = runner
            .run(&prepared.document, &prepared.arg_values, prepared.options)
            .map_err(|e| rpc_error(-32602, e.to_string()))?;
        serde_json::to_value(RunEnvelope { batch: result }).map_err(internal_error)
    }
}

impl<
    B: PointerTargetVerifier
        + BackgroundPixelInput
        + axon_core::RecordingEvidenceProvider
        + axon_core::ObserverQuiescence,
> ToolDispatcher for Router<B>
{
    fn set_observation_redaction_context(
        &mut self,
        context: axon_core::ObservationRedactionContext,
    ) {
        self.observation_redaction = context;
    }

    fn register_replay_target(
        &mut self,
        app: &str,
        name: &str,
        locator: &axon_core::Locator,
    ) -> Result<(), String> {
        let target = axon_core::WireElementTarget {
            app: app.into(),
            name: name.into(),
        };
        let process_id = match self.semantic_names.select(&target) {
            SemanticSelection::Selected(context) => context.process_id(),
            _ => None,
        };
        self.semantic_names.register_replay_locator_for_process(
            target,
            locator.clone(),
            process_id,
        );
        Ok(())
    }

    fn dispatch(&mut self, tool: &str, params: &Map<String, Value>) -> DispatchOutcome {
        let primitive_params = primitive_dispatch_params(params);
        match self.dispatch_tool(tool, &primitive_params) {
            Ok(mut result) => {
                let dispatched_without_semantic_verification =
                    result.get("dispatchSuccess").and_then(Value::as_bool) == Some(true)
                        && result.get("success").and_then(Value::as_bool) == Some(false);
                let resolution = axon_core::replay_target_resolution(
                    params,
                    &self.semantic_names,
                    self.snapshot.as_ref(),
                );
                if let Some(resolution) = &resolution {
                    attach_target_resolution(&mut result, resolution);
                }
                DispatchOutcome {
                    success: result
                        .get("success")
                        .and_then(Value::as_bool)
                        .unwrap_or(true),
                    dispatched_without_semantic_verification,
                    resolution,
                    result,
                    error: None,
                }
            }
            Err(error) => DispatchOutcome {
                success: false,
                dispatched_without_semantic_verification: false,
                resolution: axon_core::replay_target_resolution(
                    params,
                    &self.semantic_names,
                    self.snapshot.as_ref(),
                ),
                result: Value::Null,
                error: Some(error.message),
            },
        }
    }
    fn verify(&mut self, fact: &ExpectedFact) -> Result<(), String> {
        let (app, locator) = axon_core::expected_fact_target(fact)?;
        let snapshot = self
            .backend
            .capture(&AppQuery {
                process_id: None,
                name: Some(app),
                identifier: None,
            })
            .map_err(|error| error.to_string())?;
        let resolution = axon_core::LocatorResolver::resolve(&locator, &snapshot);
        let candidate = axon_core::unique_expected_fact_candidate(fact, &resolution)?;
        let handle = snapshot.handle(candidate.index);
        let node = snapshot
            .node(candidate.index)
            .ok_or_else(|| format!("fact {} resolved outside snapshot", fact.id))?;
        let mut observed = serde_json::to_value(node)
            .map_err(|error| error.to_string())?
            .as_object()
            .cloned()
            .unwrap_or_default();
        observed.insert("exists".into(), Value::Bool(true));
        if matches!(axon_core::expected_fact_kind(fact)?, "value" | "selected")
            && let Some(value) = self
                .backend
                .read_value(&handle)
                .map_err(|error| error.to_string())?
        {
            observed.insert(
                axon_core::expected_fact_kind(fact)?.into(),
                Value::String(value),
            );
        }
        axon_core::verify_expected_fact_state(fact, &observed)
    }
    fn capture_changed_baseline(&mut self, fact: &ExpectedFact) -> Result<Value, String> {
        let app = axon_core::expected_fact_app(fact)?;
        let snapshot = self
            .backend
            .capture(&AppQuery {
                process_id: None,
                name: Some(app),
                identifier: None,
            })
            .map_err(|error| error.to_string())?;
        axon_core::changed_snapshot_baseline(&snapshot)
    }
}

use axon_core::WINDOW_IDENTITY_TOLERANCE;

/// A rectangle as a refusal quotes it.
fn describe_rect(rect: axon_core::Rect) -> String {
    format!(
        "{{x:{},y:{},width:{},height:{}}}",
        rect.x, rect.y, rect.width, rect.height
    )
}

/// A point as a refusal quotes it.
fn describe_point((x, y): (f64, f64)) -> String {
    format!("{{x:{x},y:{y}}}")
}

fn flattened(snapshot: &Snapshot) -> impl Iterator<Item = &axon_core::Node> {
    fn add<'a>(node: &'a axon_core::Node, out: &mut Vec<&'a axon_core::Node>) {
        out.push(node);
        for child in &node.children {
            add(child, out);
        }
    }
    let mut out = Vec::new();
    for window in &snapshot.app.windows {
        add(&window.root, &mut out);
    }
    out.into_iter()
}
fn bounded_ms(
    params: &Map<String, Value>,
    key: &str,
    default: u64,
    minimum: u64,
    maximum: u64,
) -> Result<Duration, JsonRpcError> {
    let value = match params.get(key) {
        None | Some(Value::Null) => default,
        Some(Value::Number(number)) => number
            .as_u64()
            .ok_or_else(|| rpc_error(-32602, format!("{key} must be a non-negative integer")))?,
        Some(_) => return Err(rpc_error(-32602, format!("{key} must be an integer"))),
    };
    if value < minimum {
        return Err(rpc_error(
            -32602,
            format!("{key} must be at least {minimum}"),
        ));
    }
    Ok(Duration::from_millis(value.min(maximum)))
}

fn app_query(params: &Map<String, Value>) -> AppQuery {
    app_query_from_parts(
        params.get("app").and_then(Value::as_str),
        params.get("identifier").and_then(Value::as_str),
    )
}

fn app_query_from_parts(app: Option<&str>, identifier: Option<&str>) -> AppQuery {
    let process_id = app.and_then(|value| value.strip_prefix("pid:").unwrap_or(value).parse().ok());
    AppQuery {
        process_id,
        name: process_id
            .is_none()
            .then(|| app.map(str::to_owned))
            .flatten(),
        identifier: identifier.map(str::to_owned),
    }
}
/// `keyboard` carries exactly one intent. Neither is an empty request and both at once is an
/// ambiguous one; each is malformed rather than a delivery decision, so each is a transport error.
fn keyboard_intent(params: &Map<String, Value>) -> Result<KeyboardIntent<'_>, JsonRpcError> {
    let text = params.get("text").and_then(Value::as_str);
    let key = params.get("key").and_then(Value::as_str);
    match (text, key) {
        (Some(text), None) => Ok(KeyboardIntent::Text(text)),
        (None, Some(key)) => Ok(KeyboardIntent::Key(key)),
        (Some(_), Some(_)) => Err(rpc_error(
            -32602,
            "keyboard takes exactly one of text and key; text is entered literally and key names a \
             keystroke, and a request carrying both does not say which it meant",
        )),
        (None, None) => Err(rpc_error(
            -32602,
            "keyboard requires exactly one of the string parameters text and key",
        )),
    }
}
fn required_str<'a>(p: &'a Map<String, Value>, key: &str) -> Result<&'a str, JsonRpcError> {
    p.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| rpc_error(-32602, format!("missing string parameter {key}")))
}
/// Stamps the four stable delivery fields onto an action result.
fn delivered(mut result: Value, policy: DeliveryPolicy, rung: DeliveryRung) -> Value {
    if let Some(object) = result.as_object_mut() {
        DeliveryOutcome::dispatched(policy, rung).merge_into(object);
    }
    result
}

fn rpc_error(code: i64, message: impl Into<String>) -> JsonRpcError {
    JsonRpcError {
        code,
        message: message.into(),
        data: None,
    }
}
fn capability_unavailable(tool: &str, capability: &str, reason: &str) -> JsonRpcError {
    JsonRpcError {
        code: -32004,
        message: format!("tool {tool} requires unavailable capability {capability}"),
        data: Some(
            json!({"code":"capability-unavailable","tool":tool,"capability":capability,"reason":reason}),
        ),
    }
}
fn backend_error(e: axon_core::BackendError) -> JsonRpcError {
    match e {
        // A typed refusal names which capability is unavailable and, in `code`, *which* refusal it
        // is. Without this arm every one of them flattened into an untyped -32000 carrying only a
        // sentence, which is how a caller lost the ability to tell a Wayland session from an X
        // server without RECORD -- and is exactly what axn/220 fixed on macOS.
        axon_core::BackendError::CapabilityReason {
            capability,
            code,
            reason,
            diagnostic,
        } => JsonRpcError {
            code: -32004,
            message: format!("capability {} is unavailable: {reason}", capability.key()),
            data: Some(
                json!({"kind":"capability-unavailable","code":code,"capability":capability.key(),"reason":reason,"diagnostic":diagnostic}),
            ),
        },
        e => rpc_error(-32000, e.to_string()),
    }
}
fn internal_error(e: serde_json::Error) -> JsonRpcError {
    rpc_error(-32603, e.to_string())
}

pub fn parse_request(line: &str) -> Result<JsonRpcRequest, JsonRpcResponse> {
    serde_json::from_str(line)
        .map_err(|e| JsonRpcResponse::failure(JsonRpcId::Null, rpc_error(-32700, e.to_string())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axon_core::{
        Application, BackendError, CapabilityInfo, Node, Observation, Rect, Screenshot, Window,
    };
    use std::{cell::RefCell, rc::Rc, time::Duration};

    #[test]
    fn recording_start_refuses_when_this_session_cannot_observe() {
        let mut backend = backend(vec![node("Save")], None);
        backend.observer_refusal = Some("wayland-restricted");
        let starts = Rc::clone(&backend.observer_starts);
        let mut router = Router::new(backend);

        let response = router
            .request(JsonRpcRequest::new(
                Some(JsonRpcId::Integer(1)),
                "recording.start",
                Some(json!({"scope":{"scope":"allApplications"}})),
            ))
            .unwrap();
        let JsonRpcResponse::Failure(failure) = response else {
            panic!("linux recording.start must not return empty success")
        };
        assert_eq!(failure.error.code, -32004);
        let data = failure.error.data.expect("a typed refusal carries data");
        // The whole point of the typed shape: which refusal it is survives to the wire. Before
        // this, every `BackendError` on this backend flattened into an untyped -32000, so a caller
        // could not tell a Wayland session -- where the answer is permanent -- from an X server
        // started without RECORD, where it is a server option.
        assert_eq!(data["kind"], "capability-unavailable");
        assert_eq!(data["capability"], "observeGlobalInput");
        assert_eq!(data["code"], "wayland-restricted");

        // Refused before dispatch: nothing was started, so nothing had to be abandoned.
        assert_eq!(*starts.borrow(), 0);
        assert!(router.recorder.is_none());
        assert!(!router.daemon.recording.status().recording);

        let save = router
            .request(JsonRpcRequest::new(
                Some(JsonRpcId::Integer(2)),
                "save",
                Some(json!({})),
            ))
            .unwrap();
        assert!(
            !matches!(save, JsonRpcResponse::Failure(ref failure) if failure.error.data.as_ref().is_some_and(|data| data["kind"] == "capability-unavailable"))
        );
    }

    /// The route this issue exists to open: a start that is allowed records real events and stops
    /// into an authored document, with the observer released exactly once on the way out.
    #[test]
    fn recording_records_observed_input_and_stops_into_an_authored_document() {
        let backend = backend(vec![node("Save")], None);
        let observed = Rc::clone(&backend.observed_input);
        let starts = Rc::clone(&backend.observer_starts);
        let stops = Rc::clone(&backend.observer_stops);
        let mut router = Router::new(backend);

        let started = router
            .request(JsonRpcRequest::new(
                Some(JsonRpcId::Integer(1)),
                "recording.start",
                Some(json!({"scope":{"scope":"allApplications"}})),
            ))
            .unwrap();
        assert!(matches!(started, JsonRpcResponse::Success(_)));
        assert_eq!(*starts.borrow(), 1);
        assert!(router.daemon.recording.status().recording);

        observed
            .borrow_mut()
            .push(axon_core::RecordedInputEvent::KeyDown {
                app: axon_core::RecordedAppIdentity {
                    name: "App".into(),
                    bundle_identifier: None,
                    process_id: None,
                },
                keystroke: axon_core::RecordedKeystroke::Key {
                    key: "return".into(),
                },
                timestamp_ms: 7,
            });

        let status = router
            .request(JsonRpcRequest::new(
                Some(JsonRpcId::Integer(2)),
                "recording.status",
                Some(json!({})),
            ))
            .unwrap();
        assert!(matches!(status, JsonRpcResponse::Success(_)));

        let JsonRpcResponse::Success(stopped) = router
            .request(JsonRpcRequest::new(
                Some(JsonRpcId::Integer(3)),
                "recording.stop",
                Some(json!({})),
            ))
            .unwrap()
        else {
            panic!("a stop with an observed action authors a document")
        };
        assert_eq!(stopped.result["actionCount"], 1);
        let script = stopped.result["script"]
            .as_str()
            .expect("an authored script");
        assert!(script.contains("keyboard"), "{script}");
        assert!(script.contains("return"), "{script}");
        assert!(router.recorder.is_none());
        assert!(!router.daemon.recording.status().recording);
        assert_eq!(*stops.borrow(), 1, "the observer is released exactly once");
    }

    /// A recording keeps the events its observer had not finished producing when the stop arrived.
    ///
    /// This is the failure mode a backend that reads the interface behind its listener has and a
    /// synchronous one does not: at the moment `recording.stop` is dispatched, the last events of
    /// the session exist only as undecoded input in a queue. Polling before observation has been
    /// brought to a stop, and then finishing, authors a recording that stops short of its own
    /// ending -- silently, because the count is plausible and only the tail is missing.
    #[test]
    fn stopping_keeps_the_events_the_observer_had_not_yet_produced() {
        let backend = backend(vec![node("Save")], None);
        let pending = Rc::clone(&backend.pending_until_quiesce);
        let mut router = Router::new(backend);

        router
            .request(JsonRpcRequest::new(
                Some(JsonRpcId::Integer(1)),
                "recording.start",
                Some(json!({"scope":{"scope":"allApplications"}})),
            ))
            .unwrap();

        pending
            .borrow_mut()
            .push(axon_core::RecordedInputEvent::KeyDown {
                app: axon_core::RecordedAppIdentity {
                    name: "App".into(),
                    bundle_identifier: None,
                    process_id: None,
                },
                keystroke: axon_core::RecordedKeystroke::Key {
                    key: "return".into(),
                },
                timestamp_ms: 11,
            });

        // A status poll cannot see it yet, which is what makes this a real backlog rather than an
        // event the test simply queued late.
        let status = router
            .request(JsonRpcRequest::new(
                Some(JsonRpcId::Integer(2)),
                "recording.status",
                Some(json!({})),
            ))
            .unwrap();
        assert!(matches!(status, JsonRpcResponse::Success(_)));
        assert_eq!(pending.borrow().len(), 1, "still behind");

        let JsonRpcResponse::Success(stopped) = router
            .request(JsonRpcRequest::new(
                Some(JsonRpcId::Integer(3)),
                "recording.stop",
                Some(json!({})),
            ))
            .unwrap()
        else {
            panic!("a stop that quiesced its observer authors what it was still producing")
        };
        assert_eq!(
            stopped.result["actionCount"], 1,
            "the recording lost the action its observer produced while stopping"
        );
    }

    #[test]
    fn semantic_resolution_captures_selected_pid_on_first_try() {
        let mut backend = backend(vec![node("Save")], None);
        backend.snapshot.app.process_id = Some(4101);
        let queries = backend.capture_queries.clone();
        let mut router = Router::new(backend);
        let names = router.register_snapshot(
            &router.backend.snapshot.clone(),
            SemanticRegistrationCoverage::Complete,
        );
        let name = names
            .into_iter()
            .find(|name| name.label == "Save")
            .unwrap()
            .name;

        let result = router.resolve(
            json!({"target":{"app":"4101","name":name}})
                .as_object()
                .unwrap(),
        );
        assert!(result.is_ok());
        assert_eq!(
            queries.borrow().as_slice(),
            &[AppQuery {
                process_id: Some(4101),
                name: None,
                identifier: None,
            }]
        );
    }

    #[test]
    fn text_location_and_look_share_bare_pid_parsing() {
        assert_eq!(
            app_query_from_parts(Some("12336"), None),
            AppQuery {
                process_id: Some(12336),
                name: None,
                identifier: None,
            }
        );
        assert_eq!(
            app_query_from_parts(Some("App"), None),
            AppQuery {
                process_id: None,
                name: Some("App".into()),
                identifier: None,
            }
        );
    }

    #[test]
    fn look_refuses_all_process_listing_instead_of_ignoring_it() {
        let mut router = Router::new(backend(vec![], None));
        let response = router
            .request(request("look", json!({"all":true})))
            .unwrap();
        let JsonRpcResponse::Failure(failure) = response else {
            panic!("all-process listing must fail until the backend implements it")
        };
        assert!(
            failure
                .error
                .message
                .contains("all-process application listing")
        );
    }

    #[test]
    fn name_record_recapture_stays_on_its_recorded_pid() {
        let mut backend = backend(vec![node("Save")], None);
        backend.snapshot.app.process_id = Some(4101);
        backend.snapshot.app.name = "Shared".into();
        backend.snapshot.app.identifier = Some("com.example.shared".into());
        let queries = backend.capture_queries.clone();
        let mut router = Router::new(backend);
        let names = router.register_snapshot(
            &router.backend.snapshot.clone(),
            SemanticRegistrationCoverage::Complete,
        );
        let name = names
            .into_iter()
            .find(|name| name.label == "Save")
            .unwrap()
            .name;

        let mut newer = Snapshot::new(Application {
            process_id: Some(4202),
            name: "Shared".into(),
            identifier: Some("com.example.shared".into()),
            menu_bars: Vec::new(),
            windows: vec![Window {
                title: None,
                root: node("Other"),
            }],
        });
        newer.id = axon_core::SnapshotId("newer".into());
        router
            .semantic_names
            .register(&newer, SemanticRegistrationCoverage::Complete);

        let result = router.resolve(
            json!({"target":{"app":"Shared","name":name}})
                .as_object()
                .unwrap(),
        );
        assert!(result.is_ok());
        assert_eq!(queries.borrow().last().unwrap().process_id, Some(4101));
    }

    #[test]
    fn native_result_uses_structured_target_resolution() {
        let mut result = json!({"resolution":{"status":"unique"}});
        let resolution: axon_core::TargetResolution = serde_json::from_value(json!({
            "status":"ambiguous","confidence":"none","path":"fullSnapshot","context":"complete"
        }))
        .unwrap();
        attach_target_resolution(&mut result, &resolution);
        assert!(result.get("resolution").is_none());
        assert_eq!(result["targetResolution"]["status"], "ambiguous");
    }

    #[test]
    fn replay_metadata_is_stripped_from_semantic_targets_before_native_dispatch() {
        let params = json!({
            "target": {"app":"Editor", "name":"save", "locator":{"role":"button"}, "recordedAt":12},
            "to": {"x":1, "y":2, "recordedAt":12},
            "value": "draft"
        })
        .as_object()
        .unwrap()
        .clone();

        let primitive = primitive_dispatch_params(&params);
        assert_eq!(primitive["target"], json!({"app":"Editor", "name":"save"}));
        assert_eq!(primitive["to"], params["to"]);
        assert_eq!(primitive["value"], "draft");
    }

    #[test]
    fn save_exports_durable_locators_for_semantic_click_and_type() {
        let mut router = Router::new(backend(vec![node("Field")], Some("before")));
        let name = router.register_snapshot(
            &router.backend.snapshot.clone(),
            SemanticRegistrationCoverage::Complete,
        )[0]
        .name
        .clone();
        for (method, extra) in [("click", json!({})), ("type", json!({"value":"after"}))] {
            let mut params = extra.as_object().unwrap().clone();
            params.insert("target".into(), json!({"app":"App","name":name}));
            router
                .request(request(method, Value::Object(params)))
                .unwrap();
        }

        let export = router
            .daemon
            .history
            .export_script("default", false, None, None, None)
            .unwrap();
        let document = axon_core::AxnCodec::parse(&export.script).unwrap();
        assert_eq!(document.actions.len(), 2);
        assert!(
            document
                .actions
                .iter()
                .all(|action| { action.params["target"].get("locator").is_some() })
        );
    }

    fn coverage_trim(node: &mut Node, depth: usize) {
        if depth == 0 {
            if !node.children.is_empty() {
                node.truncation_reason = Some("native full-app depth cap".into());
                node.child_count = Some(node.children.len());
                node.children.clear();
            }
        } else {
            for child in &mut node.children {
                coverage_trim(child, depth - 1);
            }
        }
    }

    fn coverage_router() -> Router<FakeBackend> {
        let mut group = node("Panel");
        group.children = vec![node("Leaf")];
        group.child_count = Some(1);
        let mut sibling = node("OtherPanel");
        sibling.children = vec![node("Leaf")];
        sibling.child_count = Some(1);
        let mut fake = backend(vec![group, sibling], None);
        fake.snapshot.app.windows[0].root.child_count = Some(2);
        fake.snapshot.app.process_id = Some(4101);
        Router::new(fake)
    }

    fn coverage_call(router: &mut Router<FakeBackend>, method: &str, params: Value) -> Value {
        match router.request(request(method, params)).unwrap() {
            JsonRpcResponse::Success(response) => response.result,
            JsonRpcResponse::Failure(response) => panic!("{method} failed: {:?}", response.error),
        }
    }

    fn coverage_leaf_name(router: &mut Router<FakeBackend>) -> String {
        let full = coverage_call(router, "look", json!({"app":"App","screenshot":false}));
        let name = full
            .pointer("/app/windows/0/root/children/0/children/0/name")
            .and_then(Value::as_str)
            .expect("full look issues leaf name")
            .to_owned();
        assert!(
            name.contains("panel"),
            "duplicate leaf labels require ancestry: {name}"
        );
        name
    }

    fn coverage_invoke(router: &mut Router<FakeBackend>, name: &str) {
        let before = router.backend.invoked_handles.borrow().len();
        let result = coverage_call(
            router,
            "invoke",
            json!({"target":{"app":"App","name":name},"name":"Invoke"}),
        );
        assert_eq!(result["resolution"]["status"], "unique");
        assert_eq!(result["dispatch"]["success"], true);
        let handles = router.backend.invoked_handles.borrow();
        assert_eq!(handles.len(), before + 1);
        let live = router.snapshot.as_ref().unwrap();
        assert_eq!(live.app.process_id, Some(4101));
        assert_eq!(handles.last(), Some(&live.handle(2)));
        assert_eq!(live.node(2).unwrap().identifier.as_deref(), Some("Leaf"));
        assert_eq!(
            router.backend.invokes.borrow().last().map(String::as_str),
            Some("Invoke")
        );
        assert_eq!(
            router
                .backend
                .capture_queries
                .borrow()
                .last()
                .unwrap()
                .process_id,
            Some(4101)
        );
    }

    fn coverage_empty_page(router: &mut Router<FakeBackend>, app: &str, name: &str) {
        let previous_id = router
            .backend
            .captured_snapshots
            .borrow()
            .last()
            .unwrap()
            .id
            .clone();
        let captures_before = router.backend.capture_queries.borrow().len();
        let SemanticSelection::Selected(context) =
            router.semantic_names.select(&axon_core::WireElementTarget {
                app: app.into(),
                name: name.into(),
            })
        else {
            panic!("page target must be selected")
        };
        let recorded = context.recorded_handle().unwrap();
        let cached = router
            .backend
            .captured_snapshots
            .borrow()
            .last()
            .is_some_and(|snapshot| {
                snapshot
                    .index_for_handle(recorded)
                    .ok()
                    .and_then(|index| snapshot.node(index))
                    .is_some()
            });
        let page = coverage_call(
            router,
            "look",
            json!({"target":{"app":app,"name":name},"offset":0,"limit":1,"direct":true}),
        );
        assert_eq!(page["children"]["total"], 0);
        assert_eq!(page["children"]["tree"], "[]");
        assert_eq!(page["children"]["parent"]["app"], app);
        let queries = router.backend.capture_queries.borrow();
        assert_eq!(queries.len(), captures_before + usize::from(!cached));
        if !cached {
            assert_eq!(queries.last().unwrap().process_id, Some(4101));
            assert!(queries.last().unwrap().name.is_none());
            assert!(queries.last().unwrap().identifier.is_none());
        }
        let requests = router.backend.child_requests.borrow();
        let (handle, _) = requests.last().unwrap();
        assert_eq!(handle.0.split_once(':').unwrap().0 == previous_id.0, cached);
        assert!(handle.0.ends_with(":2"));
        assert_eq!(
            router.backend.child_requests.borrow().last().unwrap().1,
            axon_core::ChildPageRequest {
                offset: 0,
                limit: Some(1),
                include_descendants: false
            }
        );
    }

    #[test]
    fn coverage_registration_retains_name_after_depth_zero_capture() {
        let mut router = coverage_router();
        let name = coverage_leaf_name(&mut router);
        let shallow = coverage_call(
            &mut router,
            "look",
            json!({"app":"App","screenshot":false,"depth":0,"childDepth":0,"frames":false}),
        );
        assert!(shallow.pointer("/app/windows/0/root/children").is_none());
        coverage_invoke(&mut router, &name);
    }

    #[test]
    fn coverage_registration_retains_name_after_empty_leaf_page() {
        let mut router = coverage_router();
        let name = coverage_leaf_name(&mut router);
        coverage_empty_page(&mut router, "App", &name);
        coverage_invoke(&mut router, &name);
    }

    #[test]
    fn coverage_registration_combined_alias_page_keeps_canonical_identity() {
        for alias in ["4101", APP_IDENTITY] {
            let mut router = coverage_router();
            let name = coverage_leaf_name(&mut router);
            coverage_call(
                &mut router,
                "look",
                json!({"app":"App","screenshot":false,"childDepth":0}),
            );
            coverage_empty_page(&mut router, alias, &name);
            let page_snapshot = router.snapshot.as_ref().unwrap();
            assert_eq!(page_snapshot.app.name, "App");
            assert_eq!(page_snapshot.app.identifier.as_deref(), Some(APP_IDENTITY));
            assert_eq!(page_snapshot.app.process_id, Some(4101));
            coverage_invoke(&mut router, &name);
        }
    }

    #[test]
    fn coverage_registration_paging_after_action_and_prior_page_refreshes_handle() {
        let mut router = coverage_router();
        let name = coverage_leaf_name(&mut router);
        coverage_invoke(&mut router, &name);
        coverage_empty_page(&mut router, "4101", &name);
        coverage_empty_page(&mut router, APP_IDENTITY, &name);
        coverage_invoke(&mut router, &name);
    }

    #[test]
    fn coverage_registration_explicit_bound_without_truncation_retains_names() {
        let mut router = coverage_router();
        let name = coverage_leaf_name(&mut router);
        router.backend.snapshot.app.windows[0].root.children.clear();
        let bounded = coverage_call(
            &mut router,
            "look",
            json!({"app":"App","childDepth":99,"screenshot":false}),
        );
        assert!(
            bounded
                .pointer("/app/windows/0/root/truncationReason")
                .is_none()
        );
        router.backend.snapshot = coverage_router().backend.snapshot;
        coverage_invoke(&mut router, &name);
    }

    #[test]
    fn coverage_registration_native_descendant_truncation_retains_names() {
        let mut router = coverage_router();
        let name = coverage_leaf_name(&mut router);
        let group = &mut router.backend.snapshot.app.windows[0].root.children[0];
        group.children.clear();
        group.truncation_reason = Some("native safety limit".into());
        coverage_call(&mut router, "look", json!({"app":"App","screenshot":false}));
        router.backend.snapshot = coverage_router().backend.snapshot;
        coverage_invoke(&mut router, &name);
    }

    #[test]
    fn coverage_registration_display_only_controls_revoke_omitted_names() {
        for options in [
            json!({"depth":0}),
            json!({"frames":false}),
            json!({"tree":false}),
            json!({"format":"debug"}),
            json!({}),
        ] {
            let mut router = coverage_router();
            let name = coverage_leaf_name(&mut router);
            router.backend.snapshot.app.windows[0].root.children.clear();
            let mut params = options.as_object().unwrap().clone();
            params.insert("app".into(), json!("App"));
            params.insert("screenshot".into(), json!(false));
            coverage_call(&mut router, "look", Value::Object(params));
            router.backend.snapshot = coverage_router().backend.snapshot;
            let response = router
                .request(request(
                    "invoke",
                    json!({"target":{"app":"App","name":name},"name":"Invoke"}),
                ))
                .unwrap();
            let JsonRpcResponse::Failure(failure) = response else {
                panic!("complete capture must revoke omitted names");
            };
            assert_eq!(failure.error.data.unwrap()["status"], "missing");
            assert!(router.backend.invoked_handles.borrow().is_empty());
        }
    }

    #[test]
    fn coverage_registration_all_leaf_page_is_still_partial() {
        let mut router = coverage_router();
        let name = coverage_leaf_name(&mut router);
        let page = coverage_call(
            &mut router,
            "look",
            json!({"target":{"app":"4101","name":name},"all":true}),
        );
        assert_eq!(page["children"]["total"], 0);
        assert_eq!(page["children"]["tree"], "[]");
        coverage_invoke(&mut router, &name);
    }

    #[test]
    fn coverage_registration_stability_classifies_native_truncation() {
        for single in [true, false] {
            let mut router = coverage_router();
            let name = coverage_leaf_name(&mut router);
            let group = &mut router.backend.snapshot.app.windows[0].root.children[0];
            group.children.clear();
            group.truncation_reason = Some("native safety limit".into());
            let mut params = json!({"app":"App","condition":"stable","stableMs":0,"timeoutMs":100});
            if single {
                params[axon_core::SINGLE_STABILITY_CAPTURE] = json!(true);
            }
            coverage_call(&mut router, "wait_for_stability", params);
            router.backend.snapshot = coverage_router().backend.snapshot;
            coverage_invoke(&mut router, &name);
        }
    }

    fn coverage_deep_page() -> (Router<FakeBackend>, String) {
        let mut router = coverage_router();
        let mut deep = node("Deep");
        deep.children = vec![node("Tip")];
        deep.child_count = Some(1);
        router.backend.snapshot.app.windows[0].root.children[0].children = vec![deep];
        router.backend.full_capture_depth = Some(1);
        let full = coverage_call(&mut router, "look", json!({"app":"App","screenshot":false}));
        assert!(
            full.pointer("/app/windows/0/root/children/0/children/0")
                .is_none()
        );
        let parent = full
            .pointer("/app/windows/0/root/children/0/name")
            .unwrap()
            .as_str()
            .unwrap();
        let page = coverage_call(
            &mut router,
            "look",
            json!({"target":{"app":"4101","name":parent},"direct":true,"limit":1}),
        );
        let children: Value =
            serde_json::from_str(page["children"]["tree"].as_str().unwrap()).unwrap();
        assert_eq!(page["children"]["total"], 1);
        let name = children[0]["name"].as_str().unwrap().to_owned();
        assert!(name.contains("deep"));
        (router, name)
    }

    #[test]
    fn coverage_registration_page_only_target_continues_without_full_recapture() {
        let (mut router, name) = coverage_deep_page();
        let captures = router.backend.capture_queries.borrow().len();
        let page = coverage_call(
            &mut router,
            "look",
            json!({"target":{"app":APP_IDENTITY,"name":name},"direct":true,"limit":1}),
        );
        assert_eq!(router.backend.capture_queries.borrow().len(), captures);
        assert_eq!(captures, 1);
        let children: Value =
            serde_json::from_str(page["children"]["tree"].as_str().unwrap()).unwrap();
        assert_eq!(page["children"]["total"], 1);
        assert!(children[0]["name"].as_str().unwrap().contains("tip"));
        assert_eq!(router.snapshot.as_ref().unwrap().app.name, "App");
        assert_eq!(router.snapshot.as_ref().unwrap().app.process_id, Some(4101));
    }

    #[test]
    fn coverage_registration_evicted_page_only_target_returns_semantic_missing() {
        let (mut router, name) = coverage_deep_page();
        coverage_call(&mut router, "look", json!({"app":"App","screenshot":false}));
        let pages = router.backend.child_requests.borrow().len();
        let response = router
            .request(request(
                "look",
                json!({"target":{"app":"4101","name":name},"direct":true}),
            ))
            .unwrap();
        let JsonRpcResponse::Failure(failure) = response else {
            panic!("omitted live target must be missing")
        };
        assert_eq!(failure.error.code, -32002);
        assert_eq!(failure.error.data.unwrap()["status"], "missing");
        assert_eq!(router.backend.child_requests.borrow().len(), pages);
        assert_eq!(
            router
                .backend
                .capture_queries
                .borrow()
                .last()
                .unwrap()
                .process_id,
            Some(4101)
        );
    }

    #[test]
    fn coverage_registration_page_operational_errors_do_not_retry() {
        for (query_failure, evict, stale_pages) in [
            (true, false, 0),
            (false, false, 0),
            (false, true, 0),
            (false, false, 1),
        ] {
            let mut router = coverage_router();
            let name = coverage_leaf_name(&mut router);
            router.backend.retention_failure = query_failure;
            router.backend.page_failure = !query_failure;
            router.backend.stale_pages_remaining = stale_pages;
            if evict {
                router.backend.captured_snapshots.borrow_mut().clear();
            }
            let captures = router.backend.capture_queries.borrow().len();
            let response = router
                .request(request(
                    "look",
                    json!({"target":{"app":"4101","name":name},"direct":true}),
                ))
                .unwrap();
            let JsonRpcResponse::Failure(failure) = response else {
                panic!("operation must fail")
            };
            assert_eq!(failure.error.code, -32000);
            assert!(failure.error.message.contains(if query_failure {
                "injected cache failure"
            } else {
                "injected page failure"
            }));
            assert_eq!(
                router.backend.capture_queries.borrow().len(),
                captures + usize::from(evict || stale_pages > 0)
            );
            assert_eq!(
                router.backend.child_requests.borrow().len(),
                usize::from(!query_failure) + stale_pages
            );
        }
    }

    #[test]
    fn coverage_registration_page_cache_race_retries_stale_once() {
        for stale_pages in [1, 2] {
            let mut router = coverage_router();
            let name = coverage_leaf_name(&mut router);
            router.backend.stale_pages_remaining = stale_pages;
            let response = router
                .request(request(
                    "look",
                    json!({"target":{"app":"4101","name":name},"direct":true}),
                ))
                .unwrap();
            if stale_pages == 1 {
                let JsonRpcResponse::Success(success) = response else {
                    panic!("one stale cache race must recover")
                };
                assert_eq!(success.result["children"]["total"], 0);
            } else {
                let JsonRpcResponse::Failure(failure) = response else {
                    panic!("second stale page must stop retrying")
                };
                assert_eq!(failure.error.code, -32002);
                assert_eq!(failure.error.data.unwrap()["status"], "missing");
            }
            assert_eq!(router.backend.retention_queries.borrow().len(), 1);
            assert_eq!(router.backend.capture_queries.borrow().len(), 2);
            assert_eq!(
                router
                    .backend
                    .capture_queries
                    .borrow()
                    .last()
                    .unwrap()
                    .process_id,
                Some(4101)
            );
            assert_eq!(router.backend.child_requests.borrow().len(), 2);
        }
    }

    #[test]
    fn coverage_registration_page_only_cache_race_returns_semantic_missing() {
        let (mut router, name) = coverage_deep_page();
        router.backend.stale_pages_remaining = 1;
        let pages = router.backend.child_requests.borrow().len();
        let response = router
            .request(request(
                "look",
                json!({"target":{"app":"4101","name":name},"direct":true}),
            ))
            .unwrap();
        let JsonRpcResponse::Failure(failure) = response else {
            panic!("full app cannot resolve page-only name")
        };
        assert_eq!(failure.error.code, -32002);
        assert_eq!(failure.error.data.unwrap()["status"], "missing");
        assert_eq!(router.backend.child_requests.borrow().len(), pages + 1);
        assert_eq!(
            router
                .backend
                .capture_queries
                .borrow()
                .last()
                .unwrap()
                .process_id,
            Some(4101)
        );
    }

    #[test]
    fn coverage_registration_app_list_does_not_revoke_names() {
        let mut router = coverage_router();
        let name = coverage_leaf_name(&mut router);
        coverage_call(&mut router, "look", json!({}));
        coverage_invoke(&mut router, &name);
    }

    #[derive(Clone)]
    struct FakeBackend {
        snapshot: Snapshot,
        captured_snapshots: Rc<RefCell<Vec<Snapshot>>>,
        full_capture_depth: Option<usize>,
        retention_failure: bool,
        stale_pages_remaining: usize,
        page_failure: bool,
        retention_queries: Rc<RefCell<Vec<SnapshotHandle>>>,
        invoked_handles: Rc<RefCell<Vec<SnapshotHandle>>>,
        child_requests: Rc<RefCell<Vec<(SnapshotHandle, axon_core::ChildPageRequest)>>>,
        capture_queries: Rc<RefCell<Vec<AppQuery>>>,
        pointer_target_matches: bool,
        verified_handles: Rc<RefCell<Vec<SnapshotHandle>>>,
        value: Rc<RefCell<Option<String>>>,
        value_reads: Rc<RefCell<Vec<Option<String>>>>,
        clicks: Rc<RefCell<usize>>,
        scrolls: Rc<RefCell<usize>>,
        invokes: Rc<RefCell<Vec<String>>>,
        keystrokes: Rc<RefCell<usize>>,
        focuses: Rc<RefCell<usize>>,
        /// Where the real pointer sits. A click moves it, which is why the transaction restores it.
        pointer: Rc<RefCell<(f64, f64)>>,
        /// Whether the foreground can be read at all, which is not the same as nothing holding it.
        foreground_readable: bool,
        /// A pointer that will not go back where it started.
        refuses_pointer_move: bool,
        /// Whether this session advertises a usable global input device, which is what decides
        /// between "opt in and it works" and "this cannot happen here".
        pointer_capability_usable: bool,
        /// Whether this backend can capture, prove, and restore the foreground. Without it the
        /// foreground rung is withheld rather than dispatched unrestored.
        foreground_transaction: bool,
        frontmost: Rc<RefCell<Option<String>>>,
        /// Applications that refuse to come forward, so activation cannot be proved.
        refuses_activation: Rc<RefCell<Vec<String>>>,
        activations: Rc<RefCell<Vec<String>>>,
        /// What the planner answers for any target. Unavailable by default, which is the state
        /// every case that is not about the pixel rung wants.
        click_plan: Rc<RefCell<Result<PixelPlan, BackendError>>>,
        keyboard_plan: Rc<RefCell<Result<PixelPlan, BackendError>>>,
        pixel_result: Rc<RefCell<Result<PixelDispatch, PixelDispatchError>>>,
        /// What was asked to be planned, and what was actually delivered. Recorded so a test can
        /// prove the identity the router bound with, and that a refusal sent nothing.
        planned: Rc<RefCell<Vec<PlanRequest>>>,
        pixel_dispatches: Rc<RefCell<Vec<PixelTarget>>>,
        /// What OCR finds on screen, in the same coordinate space as accessibility frames.
        recognized_text: Rc<RefCell<Vec<RecognizedText>>>,
        /// Where each window is *now*, keyed by native window id. A missing entry models a
        /// geometry read that did not answer, which is not the same as a window that has moved.
        window_rects: Rc<RefCell<std::collections::HashMap<u32, Rect>>>,
        /// The window a visual observation reports it was taken from.
        source_window: Rc<RefCell<Option<SourceWindow>>>,
        /// Why this fake's observer refuses to start, or `None` when it can.
        ///
        /// A code rather than a flag, because the wire contract this pins is that the *specific*
        /// refusal survives to the caller. A boolean would let a test pass while the daemon
        /// flattened every reason into one.
        observer_refusal: Option<&'static str>,
        /// Events the observer hands over on the next poll, drained as they are taken.
        observed_input: Rc<RefCell<Vec<axon_core::RecordedInputEvent>>>,
        /// Events this observer only surrenders once observation has been quiesced, standing in
        /// for an enrichment thread still working through its backlog when `recording.stop`
        /// arrives. Without a fake that can be *behind*, no route test can tell a recording that
        /// keeps its ending from one that drops it.
        pending_until_quiesce: Rc<RefCell<Vec<axon_core::RecordedInputEvent>>>,
        observer_starts: Rc<RefCell<usize>>,
        observer_stops: Rc<RefCell<usize>>,
    }

    impl axon_core::ObserverQuiescence for FakeBackend {
        fn quiesce_global_input(&mut self) {
            let caught_up = std::mem::take(&mut *self.pending_until_quiesce.borrow_mut());
            self.observed_input.borrow_mut().extend(caught_up);
        }
    }

    impl axon_core::GlobalInputObserver for FakeBackend {
        fn start(&mut self, _: &axon_core::RecordingScope) -> Result<(), BackendError> {
            *self.observer_starts.borrow_mut() += 1;
            Ok(())
        }
        fn poll(
            &mut self,
            _: Duration,
        ) -> Result<Vec<axon_core::RecordedInputEvent>, BackendError> {
            Ok(std::mem::take(&mut *self.observed_input.borrow_mut()))
        }
        fn stop(&mut self) -> Result<(), BackendError> {
            *self.observer_stops.borrow_mut() += 1;
            Ok(())
        }
        fn is_recording(&self) -> bool {
            *self.observer_starts.borrow() > *self.observer_stops.borrow()
        }
    }

    impl axon_core::RecordingEvidenceProvider for FakeBackend {
        fn read_focused(
            &mut self,
        ) -> Result<Option<axon_core::RecordedFocusedEvidence>, BackendError> {
            Ok(None)
        }
        fn capture_snapshot(
            &mut self,
            _: &axon_core::RecordedAppIdentity,
        ) -> Result<Option<Snapshot>, BackendError> {
            Ok(Some(self.snapshot.clone()))
        }
        fn settle(
            &mut self,
            _: usize,
            _: &str,
        ) -> Result<axon_core::RecordedSettleEvidence, BackendError> {
            Ok(Default::default())
        }
    }
    /// One planning request the router made: the application identity it bound against, and the
    /// element and point when the action had one.
    #[derive(Clone, Debug)]
    struct PlanRequest {
        application: String,
        handle: Option<SnapshotHandle>,
        point: Option<(f64, f64)>,
    }
    impl PointerTargetVerifier for FakeBackend {
        fn verify_pointer_target(
            &mut self,
            handle: &SnapshotHandle,
            _: (f64, f64),
        ) -> Result<bool, BackendError> {
            self.verified_handles.borrow_mut().push(handle.clone());
            Ok(self.pointer_target_matches)
        }

        fn window_rect(&mut self, window: u32) -> Result<Option<Rect>, BackendError> {
            Ok(self.window_rects.borrow().get(&window).copied())
        }
    }
    impl BackgroundPixelInput for FakeBackend {
        /// A fake given no recognized text behaves like the trait default: a backend that cannot
        /// recognize screen text says so rather than reporting none. Only a test that supplies text
        /// turns this into an OCR-capable backend.
        fn capture_visuals(
            &mut self,
            app: &AppQuery,
            screenshot: bool,
            screen_text: bool,
        ) -> Result<VisualObservation, BackendError> {
            let recognized = self.recognized_text.borrow().clone();
            if screen_text && recognized.is_empty() {
                return Err(BackendError::Capability {
                    capability: Capability::Screenshot,
                    reason: "screen text recognition is unavailable on this backend".into(),
                    diagnostic: None,
                });
            }
            let image = screenshot.then(|| self.screenshot(app)).transpose()?;
            Ok(VisualObservation {
                screenshot: image,
                recognized_text: recognized,
                source_window: *self.source_window.borrow(),
            })
        }

        fn plan_pixel_click(
            &mut self,
            application: &str,
            handle: &SnapshotHandle,
            point: (f64, f64),
        ) -> Result<PixelPlan, BackendError> {
            self.planned.borrow_mut().push(PlanRequest {
                application: application.into(),
                handle: Some(handle.clone()),
                point: Some(point),
            });
            self.click_plan.borrow().clone()
        }
        fn plan_pixel_keyboard(&mut self, application: &str) -> Result<PixelPlan, BackendError> {
            self.planned.borrow_mut().push(PlanRequest {
                application: application.into(),
                handle: None,
                point: None,
            });
            self.keyboard_plan.borrow().clone()
        }
        fn dispatch_pixel_click(
            &mut self,
            target: &PixelTarget,
        ) -> Result<PixelDispatch, PixelDispatchError> {
            let outcome = self.pixel_result.borrow().clone();
            if outcome.is_ok() {
                self.pixel_dispatches.borrow_mut().push(target.clone());
            }
            outcome
        }
        fn dispatch_pixel_keyboard(
            &mut self,
            target: &PixelTarget,
            _: KeyboardIntent<'_>,
        ) -> Result<PixelDispatch, PixelDispatchError> {
            let outcome = self.pixel_result.borrow().clone();
            if outcome.is_ok() {
                self.pixel_dispatches.borrow_mut().push(target.clone());
            }
            outcome
        }
    }
    impl PlatformBackend for FakeBackend {
        /// This fake records, so by default it claims the observer seam. Without the override it
        /// would inherit the core default that refuses, and `recording.start`'s capability
        /// preflight would turn every recording test here into a capability refusal.
        fn global_input_observer(
            &mut self,
        ) -> Result<&mut dyn axon_core::GlobalInputObserver, BackendError> {
            match self.observer_refusal {
                Some(code) => Err(BackendError::CapabilityReason {
                    capability: Capability::ObserveGlobalInput,
                    code,
                    reason: "this is a Wayland session".into(),
                    diagnostic: None,
                }),
                None => Ok(self),
            }
        }
        fn capabilities(&self) -> Result<Vec<CapabilityInfo>, BackendError> {
            Ok(vec![
                CapabilityInfo {
                    capability: Capability::PointerInput,
                    usable: self.pointer_capability_usable,
                    restriction: (!self.pointer_capability_usable)
                        .then(|| "no global pointer device in this session".to_string()),
                },
                CapabilityInfo {
                    capability: Capability::KeyboardInput,
                    usable: self.pointer_capability_usable,
                    restriction: (!self.pointer_capability_usable)
                        .then(|| "no global keyboard device in this session".to_string()),
                },
            ])
        }
        fn enumerate_applications(&self) -> Result<Vec<Application>, BackendError> {
            Ok(vec![])
        }
        fn capture(&mut self, query: &AppQuery) -> Result<Snapshot, BackendError> {
            self.capture_queries.borrow_mut().push(query.clone());
            let mut snapshot = Snapshot::new(self.snapshot.app.clone());
            if let Some(depth) = self.full_capture_depth {
                for window in &mut snapshot.app.windows {
                    coverage_trim(&mut window.root, depth);
                }
            }
            *self.captured_snapshots.borrow_mut() = vec![snapshot.clone()];
            Ok(snapshot)
        }
        fn retains_handle(&mut self, handle: &SnapshotHandle) -> Result<bool, BackendError> {
            self.retention_queries.borrow_mut().push(handle.clone());
            if self.retention_failure {
                return Err(BackendError::Operation {
                    operation: "cache query".into(),
                    message: "injected cache failure".into(),
                    diagnostic: None,
                });
            }
            Ok(self
                .captured_snapshots
                .borrow()
                .last()
                .is_some_and(|snapshot| {
                    snapshot
                        .index_for_handle(handle)
                        .ok()
                        .and_then(|index| snapshot.node(index))
                        .is_some()
                }))
        }
        fn capture_child_page(
            &mut self,
            target: &SnapshotHandle,
            request: axon_core::ChildPageRequest,
        ) -> Result<axon_core::ChildPageCapture, BackendError> {
            self.child_requests
                .borrow_mut()
                .push((target.clone(), request));
            let parent = self
                .captured_snapshots
                .borrow()
                .last()
                .and_then(|snapshot| {
                    let index = snapshot.index_for_handle(target).ok()?;
                    snapshot.node(index).cloned()
                })
                .expect("paging must use a handle from the active capture");
            if self.stale_pages_remaining > 0 {
                self.stale_pages_remaining -= 1;
                self.captured_snapshots.borrow_mut().clear();
                return Err(BackendError::StaleHandle {
                    operation: "resolve handle".into(),
                    message: "injected cache race".into(),
                });
            }
            if self.page_failure {
                return Err(BackendError::Operation {
                    operation: "child page".into(),
                    message: "injected page failure".into(),
                    diagnostic: None,
                });
            }
            // Native paging starts at the cached object, not its previously captured descendants.
            let parent = flattened(&self.snapshot)
                .find(|node| node.identifier == parent.identifier)
                .expect("cached object still exists in provider")
                .clone();
            let total = parent.children.len();
            let limit = request.limit.unwrap_or(total);
            let mut children: Vec<_> = parent
                .children
                .iter()
                .skip(request.offset)
                .take(limit)
                .cloned()
                .collect();
            if !request.include_descendants {
                for child in &mut children {
                    child.children.clear();
                }
            }
            let page = axon_core::ChildPageCapture {
                snapshot: axon_core::SnapshotId::fresh(),
                parent,
                offset: request.offset,
                limit,
                total: Some(total),
                children,
            };
            let mut active = Snapshot {
                id: page.snapshot.clone(),
                app: self.snapshot.app.clone(),
            };
            active.app.windows = vec![Window {
                title: None,
                root: page.parent.clone(),
            }];
            active.app.windows[0].root.children = page.children.clone();
            *self.captured_snapshots.borrow_mut() = vec![active];
            Ok(page)
        }
        fn invoke(
            &mut self,
            handle: &SnapshotHandle,
            action: &str,
        ) -> Result<axon_core::InvokeEffect, BackendError> {
            self.captured_snapshots
                .borrow()
                .last()
                .expect("invoke requires active capture")
                .index_for_handle(handle)
                .expect("invoke requires fresh handle");
            self.invoked_handles.borrow_mut().push(handle.clone());
            self.invokes.borrow_mut().push(action.into());
            Ok(axon_core::InvokeEffect::Performed)
        }
        fn read_value(&self, _: &SnapshotHandle) -> Result<Option<String>, BackendError> {
            if !self.value_reads.borrow().is_empty() {
                return Ok(self.value_reads.borrow_mut().remove(0));
            }
            Ok(self.value.borrow().clone())
        }
        fn set_value(&mut self, _: &SnapshotHandle, value: &str) -> Result<(), BackendError> {
            *self.value.borrow_mut() = Some(value.into());
            Ok(())
        }
        fn focus(&mut self, _: &SnapshotHandle) -> Result<(), BackendError> {
            *self.focuses.borrow_mut() += 1;
            Ok(())
        }
        fn scroll(&mut self, _: &SnapshotHandle, _: (f64, f64)) -> Result<(), BackendError> {
            *self.scrolls.borrow_mut() += 1;
            Ok(())
        }
        fn observe(&mut self, _: &AppQuery, _: Duration) -> Result<Observation, BackendError> {
            unreachable!()
        }
        fn wait_for_value(
            &mut self,
            _: &SnapshotHandle,
            _: &Value,
            _: Duration,
        ) -> Result<Observation, BackendError> {
            unreachable!()
        }
        fn pointer_click(&mut self, point: (f64, f64)) -> Result<(), BackendError> {
            *self.clicks.borrow_mut() += 1;
            *self.pointer.borrow_mut() = point;
            Ok(())
        }
        fn pointer_drag(
            &mut self,
            _: (f64, f64),
            _: (f64, f64),
            _: Duration,
        ) -> Result<(), BackendError> {
            unreachable!()
        }
        fn keyboard(&mut self, _: &AppQuery, _: KeyboardIntent<'_>) -> Result<(), BackendError> {
            *self.keystrokes.borrow_mut() += 1;
            Ok(())
        }
        fn screenshot(&mut self, _: &AppQuery) -> Result<Screenshot, BackendError> {
            Err(BackendError::Capability {
                capability: Capability::Screenshot,
                reason: "requires desktop portal authorization".into(),
                diagnostic: None,
            })
        }
        fn hit_test(&mut self, _: (f64, f64)) -> Result<Option<Node>, BackendError> {
            Ok(None)
        }
        fn supports_foreground_transaction(&self) -> bool {
            self.foreground_transaction
        }
        /// The display name and the identity are deliberately different strings, as they are in the
        /// real backend: a router that hands one where the other is meant activates nothing.
        fn resolve_application(&mut self, app: &AppQuery) -> Result<Option<String>, BackendError> {
            let by_name = app
                .name
                .as_deref()
                .is_some_and(|name| name.eq_ignore_ascii_case("App"));
            let by_identifier = app.identifier.as_deref() == Some(APP_IDENTITY);
            Ok((by_name || by_identifier).then(|| APP_IDENTITY.to_string()))
        }
        fn frontmost_application(&mut self) -> Result<Option<String>, BackendError> {
            if !self.foreground_readable {
                return Err(BackendError::Operation {
                    operation: "read the foreground".into(),
                    message: "the session refused".into(),
                    diagnostic: None,
                });
            }
            Ok(self.frontmost.borrow().clone())
        }
        fn pointer_location(&mut self) -> Result<Option<(f64, f64)>, BackendError> {
            Ok(Some(*self.pointer.borrow()))
        }
        fn move_pointer(&mut self, to: (f64, f64)) -> Result<bool, BackendError> {
            if self.refuses_pointer_move {
                return Ok(false);
            }
            *self.pointer.borrow_mut() = to;
            Ok(true)
        }
        fn activate_application(&mut self, identity: &str) -> Result<bool, BackendError> {
            self.activations.borrow_mut().push(identity.into());
            if self
                .refuses_activation
                .borrow()
                .iter()
                .any(|app| app == identity)
            {
                return Ok(false);
            }
            *self.frontmost.borrow_mut() = Some(identity.into());
            Ok(true)
        }
    }
    /// Where the fake pointer starts, deliberately away from any node's centre so a click has to
    /// move it and the transaction has something real to put back.
    const POINTER_ORIGIN: (f64, f64) = (500.0, 400.0);

    /// What the backend answers with and activates by, which is not what a request carries. On
    /// Linux this is an AT-SPI bus name and object path, and the display name is "App".
    const APP_IDENTITY: &str = ":1.7/org/a11y/atspi/accessible/root";

    fn node(name: &str) -> Node {
        Node {
            role: "Button".into(),
            subrole: None,
            name: Some(name.into()),
            title: Some(name.into()),
            label: Some(name.into()),
            value: None,
            description: None,
            identifier: Some(name.into()),
            actions: vec!["Invoke".into()],
            frame: Some(Rect {
                x: 0.0,
                y: 0.0,
                width: 20.0,
                height: 20.0,
            }),
            editable: false,
            focused: None,
            enabled: None,
            checked: None,
            children: vec![],
            child_count: Some(0),
            truncation_reason: None,
        }
    }
    fn backend(nodes: Vec<Node>, value: Option<&str>) -> FakeBackend {
        let root = Node {
            children: nodes,
            ..node("root")
        };
        FakeBackend {
            captured_snapshots: Default::default(),
            full_capture_depth: None,
            retention_failure: false,
            stale_pages_remaining: 0,
            page_failure: false,
            retention_queries: Default::default(),
            invoked_handles: Default::default(),
            child_requests: Default::default(),
            capture_queries: Rc::new(RefCell::new(vec![])),
            snapshot: Snapshot::new(Application {
                process_id: None,
                name: "App".into(),
                identifier: Some(APP_IDENTITY.into()),
                menu_bars: Vec::new(),
                windows: vec![Window { title: None, root }],
            }),
            pointer_target_matches: true,
            verified_handles: Rc::new(RefCell::new(vec![])),
            value: Rc::new(RefCell::new(value.map(str::to_owned))),
            value_reads: Rc::new(RefCell::new(vec![])),
            clicks: Rc::new(RefCell::new(0)),
            scrolls: Rc::new(RefCell::new(0)),
            invokes: Rc::new(RefCell::new(vec![])),
            keystrokes: Rc::new(RefCell::new(0)),
            focuses: Rc::new(RefCell::new(0)),
            pointer: Rc::new(RefCell::new(POINTER_ORIGIN)),
            foreground_readable: true,
            refuses_pointer_move: false,
            pointer_capability_usable: false,
            foreground_transaction: false,
            frontmost: Rc::new(RefCell::new(Some("Prior".into()))),
            refuses_activation: Rc::new(RefCell::new(vec![])),
            activations: Rc::new(RefCell::new(vec![])),
            click_plan: Rc::new(RefCell::new(Ok(PixelPlan::unavailable(
                "this fake backend was given no click plan for this target",
            )))),
            keyboard_plan: Rc::new(RefCell::new(Ok(PixelPlan::unavailable(
                "this fake backend was given no keyboard plan for this application",
            )))),
            pixel_result: Rc::new(RefCell::new(Ok(PixelDispatch {
                complete: true,
                partial: None,
                frontmost_unchanged: true,
                input_focus_unchanged: true,
                pointer_unchanged: true,
            }))),
            recognized_text: Rc::new(RefCell::new(vec![])),
            window_rects: Rc::new(RefCell::new(std::collections::HashMap::new())),
            source_window: Rc::new(RefCell::new(None)),
            observer_refusal: None,
            observed_input: Rc::new(RefCell::new(vec![])),
            pending_until_quiesce: Rc::new(RefCell::new(vec![])),
            observer_starts: Rc::new(RefCell::new(0)),
            observer_stops: Rc::new(RefCell::new(0)),
            planned: Rc::new(RefCell::new(vec![])),
            pixel_dispatches: Rc::new(RefCell::new(vec![])),
        }
    }

    /// A bound plan, standing in for what the real backend builds from a Chromium window.
    fn pixel_target(aimed: bool) -> PixelTarget {
        PixelTarget {
            application: APP_IDENTITY.into(),
            process_identifier: 4242,
            window: 0x0060_0003,
            window_origin: (100.0, 80.0),
            window_size: (480.0, 320.0),
            toolkit: pixel::Toolkit {
                name: "Chromium".into(),
                version: "1.0".into(),
            },
            variant: pixel::SendVariant::Targeted,
            measured_by: "a fixture citation",
            aim: aimed.then(|| PixelAim {
                handle: SnapshotHandle("snapshot:1".into()),
                screen_point: (110.0, 90.0),
                window_point: (10.0, 10.0),
            }),
        }
    }
    fn request(method: &str, params: Value) -> JsonRpcRequest {
        JsonRpcRequest::new(Some(JsonRpcId::Integer(1)), method, Some(params))
    }

    fn call_through_mcp(router: &mut Router<FakeBackend>, arguments: Value) -> Value {
        crate::socket::mcp_response_with_request(
            &json!({"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"run","arguments":arguments}}),
            |rpc| {
                let request: JsonRpcRequest = serde_json::from_str(rpc).unwrap();
                let response = router.request(request).unwrap();
                Ok(serde_json::to_string(&response).unwrap())
            },
        )
        .unwrap()
        .unwrap()
    }

    #[test]
    fn canonical_type_and_invoke_arguments_route_without_private_aliases() {
        use axon_core::{ToolBackend, validate_tool_arguments};

        let backend = backend(vec![node("Field"), node("Button")], Some("before"));
        let value = backend.value.clone();
        let invokes = backend.invokes.clone();
        let captures = backend.capture_queries.clone();
        let mut router = Router::new(backend);
        let names = router.register_snapshot(
            &router.backend.snapshot.clone(),
            SemanticRegistrationCoverage::Complete,
        );
        let field = names.iter().find(|name| name.label == "Field").unwrap();
        let button = names.iter().find(|name| name.label == "Button").unwrap();

        let type_args = validate_tool_arguments(
            ToolBackend::Linux,
            "type",
            json!({"target":{"app":"App","name":field.name},"value":"after"}),
        )
        .unwrap();
        let response = router.request(request("type", type_args)).unwrap();
        assert!(matches!(response, JsonRpcResponse::Success(_)));
        assert_eq!(value.borrow().as_deref(), Some("after"));

        let invoke_args = validate_tool_arguments(
            ToolBackend::Linux,
            "invoke",
            json!({"target":{"app":"App","name":button.name},"name":"Invoke"}),
        )
        .unwrap();
        let response = router.request(request("invoke", invoke_args)).unwrap();
        assert!(matches!(response, JsonRpcResponse::Success(_)));
        assert_eq!(invokes.borrow().as_slice(), ["Invoke"]);

        let captures_before = captures.borrow().len();
        for (method, params) in [
            (
                "type",
                json!({"target":{"app":"App","name":field.name},"text":"alias"}),
            ),
            (
                "invoke",
                json!({"target":{"app":"App","name":button.name},"action":"Invoke"}),
            ),
        ] {
            let response = router.request(request(method, params)).unwrap();
            let JsonRpcResponse::Failure(failure) = response else {
                panic!("{method} private alias must be rejected")
            };
            assert_eq!(failure.error.code, -32602, "{method}");
        }
        assert_eq!(captures.borrow().len(), captures_before);
        assert_eq!(value.borrow().as_deref(), Some("after"));
        assert_eq!(invokes.borrow().as_slice(), ["Invoke"]);
    }

    #[test]
    fn mcp_run_validation_and_router_share_the_canonical_wire_shape() {
        let backend = backend(vec![], Some("before"));
        let value = backend.value.clone();
        let mut router = Router::new(backend);
        router.snapshot = Some(router.backend.snapshot.clone());
        let actions = json!([{"tool":"type","target":{"x":10.0,"y":10.0},"value":"after"}]);

        let executed = call_through_mcp(&mut router, json!({"actions":actions}));
        let batch = &executed["result"]["structuredContent"]["batch"];
        assert_eq!(batch["success"], true);
        assert_eq!(batch["trace"].as_array().unwrap().len(), 1);
        assert_eq!(value.borrow().as_deref(), Some("after"));

        *value.borrow_mut() = Some("before".into());
        let dry = call_through_mcp(&mut router, json!({"actions":actions,"dryRun":true}));
        assert_eq!(dry["result"]["structuredContent"]["batch"]["dryRun"], true);
        assert_eq!(
            dry["result"]["structuredContent"]["batch"]["trace"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(value.borrow().as_deref(), Some("before"));

        let unknown = crate::socket::mcp_response_with_request(
            &json!({"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"run","arguments":{"actions":[],"source":"invented"}}}),
            |_| unreachable!("unknown run keys must not reach the router"),
        )
        .unwrap()
        .unwrap();
        assert_eq!(unknown["error"]["code"], -32602);
        assert_eq!(unknown["error"]["data"]["path"], "params.arguments.source");
    }

    #[test]
    fn look_application_enumeration_matches_shared_envelope() {
        let mut router = Router::new(backend(vec![], None));
        let response = router.request(request("look", json!({}))).unwrap();
        let JsonRpcResponse::Success(success) = response else {
            panic!("look application enumeration must succeed")
        };
        let expected =
            include_str!("../../../schema/fixtures/look-applications-envelope.json").trim();
        assert_eq!(serde_json::to_string(&success.result).unwrap(), expected);
        let mcp = axon_core::mcp_tool_result(success.result, false);
        assert!(mcp["structuredContent"].is_object());
        assert_eq!(
            serde_json::to_string(&mcp["structuredContent"]).unwrap(),
            expected
        );
    }

    #[test]
    fn look_defaults_to_honest_screenshot_absence_and_opt_out_omits_the_claim() {
        let mut default_router = Router::new(backend(vec![], None));
        let response = default_router
            .request(request("look", json!({"app":"App"})))
            .unwrap();
        let JsonRpcResponse::Success(success) = response else {
            panic!()
        };
        assert_eq!(
            success.result["screenshotUnavailable"]["code"],
            "capability-unavailable"
        );
        assert!(success.result.get("screenshot").is_none());

        let mut opted_out_router = Router::new(backend(vec![], None));
        let response = opted_out_router
            .request(request("look", json!({"app":"App","screenshot":false})))
            .unwrap();
        let JsonRpcResponse::Success(success) = response else {
            panic!()
        };
        assert!(success.result.get("screenshotUnavailable").is_none());
        assert!(success.result.get("screenshot").is_none());
    }

    #[test]
    fn look_preserves_semantics_when_screen_text_is_unavailable() {
        let mut router = Router::new(backend(vec![node("semantic child")], None));
        let response = router
            .request(request(
                "look",
                json!({"app":"App","screenshot":false,"screenText":true}),
            ))
            .unwrap();
        let JsonRpcResponse::Success(success) = response else {
            panic!()
        };
        assert!(success.result.to_string().contains("semantic child"));
        assert_eq!(
            success.result["screenTextUnavailable"]["code"],
            "capability-unavailable"
        );
        assert!(success.result.get("screenText").is_none());
    }

    #[test]
    fn combined_visual_failure_reports_both_missing_outputs() {
        let mut router = Router::new(backend(vec![node("semantic child")], None));
        let response = router
            .request(request(
                "look",
                json!({"app":"App","screenshot":true,"screenText":true}),
            ))
            .unwrap();
        let JsonRpcResponse::Success(success) = response else {
            panic!()
        };
        assert!(success.result.get("screenshot").is_none());
        assert!(success.result.get("screenText").is_none());
        assert!(success.result.get("screenshotUnavailable").is_some());
        assert!(success.result.get("screenTextUnavailable").is_some());
    }

    /// A router whose OCR finds one line of text inside the first window.
    ///
    /// `captured` is where each window was when the capture was taken, in window order; `live` is
    /// where each window is now, keyed the same way, with an absent entry modelling a geometry read
    /// that did not answer.
    fn ocr_router(
        recognized: Rect,
        source: Option<SourceWindow>,
        live: Vec<(u32, Rect)>,
    ) -> Router<FakeBackend> {
        let mut backend = backend(vec![], None);
        backend.pointer_capability_usable = true;
        backend.foreground_transaction = true;
        *backend.recognized_text.borrow_mut() = vec![RecognizedText {
            text: "Backlog".into(),
            frame: recognized,
            confidence: Some(0.95),
        }];
        *backend.source_window.borrow_mut() = source;
        *backend.window_rects.borrow_mut() = live.into_iter().collect();
        Router::new(backend)
    }

    fn ocr_click_request() -> JsonRpcRequest {
        request(
            "click",
            json!({
                "target": {"location": {"app": "App", "text": "Backlog", "source": "screenshot"}},
                "deliveryPolicy": "foregroundPermitted"
            }),
        )
    }

    /// The window the text was read from, and the text inside it. The resolved point is the text's
    /// centre, {x:1575,y:410}.
    const PHOTOGRAPHED: u32 = 7;
    const OTHER_WINDOW: u32 = 8;
    const OCR_WINDOW: Rect = Rect {
        x: 1400.0,
        y: 100.0,
        width: 500.0,
        height: 900.0,
    };
    const OCR_TEXT: Rect = Rect {
        x: 1500.0,
        y: 400.0,
        width: 150.0,
        height: 20.0,
    };

    fn photographed() -> Option<SourceWindow> {
        Some(SourceWindow {
            id: PHOTOGRAPHED,
            frame: OCR_WINDOW,
        })
    }

    #[test]
    fn ocr_click_dispatches_while_the_point_still_lands_in_the_window_it_was_read_from() {
        let mut router = ocr_router(OCR_TEXT, photographed(), vec![(PHOTOGRAPHED, OCR_WINDOW)]);
        let clicks = router.backend.clicks.clone();

        let response = router.request(ocr_click_request()).unwrap();

        assert!(
            matches!(response, JsonRpcResponse::Success(_)),
            "an OCR point in a window that has not moved must still dispatch: {response:?}"
        );
        assert_eq!(*clicks.borrow(), 1);
    }

    #[test]
    fn ocr_click_refuses_with_the_measured_discrepancy_when_the_window_moved() {
        // The coordinates were computed from a capture; by dispatch time the window has moved and
        // the same numbers name somewhere else. Nothing may be posted at them.
        let moved = Rect {
            x: 100.0,
            y: 80.0,
            width: 500.0,
            height: 900.0,
        };
        let mut router = ocr_router(OCR_TEXT, photographed(), vec![(PHOTOGRAPHED, moved)]);
        let clicks = router.backend.clicks.clone();

        let response = router.request(ocr_click_request()).unwrap();

        let JsonRpcResponse::Failure(failure) = response else {
            panic!("a stale OCR target must refuse")
        };
        assert_eq!(failure.error.code, -32003);
        // The measurements that make the next occurrence diagnosable from the refusal alone.
        assert!(
            failure
                .error
                .message
                .contains("{x:1500,y:400,width:150,height:20}")
        );
        assert!(failure.error.message.contains("{x:1575,y:410}"));
        assert!(
            failure
                .error
                .message
                .contains("{x:1400,y:100,width:500,height:900}")
        );
        assert!(
            failure
                .error
                .message
                .contains("{x:100,y:80,width:500,height:900}")
        );
        assert_eq!(
            *clicks.borrow(),
            0,
            "nothing may be posted at a stale point"
        );
    }

    #[test]
    fn ocr_click_refuses_when_an_overlapping_window_of_the_same_application_covers_the_point() {
        // The case that makes "which window contains the point now" the wrong question. Two windows
        // of one application overlap at the recognized text. The photographed one has moved away,
        // and the other still covers the stale coordinates — so a guard that asks about the point
        // rather than about the window finds a perfectly stable window and dispatches into it.
        let moved = Rect {
            x: 0.0,
            y: 0.0,
            width: 500.0,
            height: 900.0,
        };
        let overlapping = Rect {
            x: 1450.0,
            y: 380.0,
            width: 400.0,
            height: 300.0,
        };
        let mut router = ocr_router(
            OCR_TEXT,
            photographed(),
            vec![(PHOTOGRAPHED, moved), (OTHER_WINDOW, overlapping)],
        );
        let clicks = router.backend.clicks.clone();

        let response = router.request(ocr_click_request()).unwrap();

        let JsonRpcResponse::Failure(failure) = response else {
            panic!("a point whose own window moved must refuse, whatever else covers it")
        };
        assert_eq!(failure.error.code, -32003);
        // The refusal is about the photographed window, not about the one that happens to cover it.
        assert!(
            failure
                .error
                .message
                .contains("{x:1400,y:100,width:500,height:900}")
        );
        assert!(
            failure
                .error
                .message
                .contains("{x:0,y:0,width:500,height:900}")
        );
        assert_eq!(
            *clicks.borrow(),
            0,
            "nothing may be posted into a window the text was never read from"
        );
    }

    #[test]
    fn ocr_click_is_not_refused_when_the_window_does_not_report_its_rectangle() {
        // An unanswered geometry read is not evidence that the point is wrong, and grounding a
        // working click on a transient fault would be the worse failure.
        let mut router = ocr_router(OCR_TEXT, photographed(), vec![]);
        let clicks = router.backend.clicks.clone();

        let response = router.request(ocr_click_request()).unwrap();

        assert!(matches!(response, JsonRpcResponse::Success(_)));
        assert_eq!(*clicks.borrow(), 1);
    }

    #[test]
    fn ocr_click_refuses_when_the_capture_did_not_report_which_window_it_read() {
        // Without provenance there is nothing to validate against, and inferring a window from the
        // point is the guess this guard exists to remove.
        let mut router = ocr_router(OCR_TEXT, None, vec![(PHOTOGRAPHED, OCR_WINDOW)]);
        let clicks = router.backend.clicks.clone();

        let response = router.request(ocr_click_request()).unwrap();

        let JsonRpcResponse::Failure(failure) = response else {
            panic!("an OCR click with no source window must refuse")
        };
        assert_eq!(failure.error.code, -32003);
        assert!(
            failure
                .error
                .message
                .contains("did not report which window")
        );
        assert_eq!(*clicks.borrow(), 0);
    }

    #[test]
    fn unimplemented_tools_have_structured_errors_before_backend_dispatch() {
        // These are not delivery decisions: the Linux daemon has no code path for them at all, so
        // they remain transport errors instead of well-formed actions the daemon declined.

        let backend = backend(vec![], None);
        let scrolls = backend.scrolls.clone();
        let mut router = Router::new(backend);
        for (tool, capability) in EXCLUDED {
            let response = router
                .request(request(
                    tool,
                    json!({"target":{"app":"missing","name":"missing"},"deliveryPolicy":"invalid"}),
                ))
                .unwrap();
            let JsonRpcResponse::Failure(failure) = response else {
                panic!("{tool} must be a JSON-RPC error")
            };
            assert_eq!(failure.error.code, -32004, "{tool}");
            assert_eq!(
                failure.error.data,
                Some(json!({
                    "code":"capability-unavailable",
                    "tool":tool,
                    "capability":capability,
                    "reason":"not-implemented"
                })),
                "{tool}"
            );
        }
        assert_eq!(*scrolls.borrow(), 0);
        assert_eq!(
            EXCLUDED.iter().map(|entry| entry.0).collect::<Vec<_>>(),
            ["navigate", "windows", "tabs", "drag", "scroll", "permit"]
        );
        for tool in ["click", "keyboard", "type", "invoke"] {
            assert!(!EXCLUDED.iter().any(|entry| entry.0 == tool), "{tool}");
        }
    }

    fn refusal(response: &JsonRpcResponse) -> &Value {
        let JsonRpcResponse::Success(success) = response else {
            panic!("a policy or capability denial is an action result, not a transport error")
        };
        &success.result
    }

    #[test]
    fn click_refuses_without_a_backend_call_and_names_the_missing_mechanism() {
        let backend = backend(vec![], None);
        let _handle = backend.snapshot.handle(0);
        let clicks = backend.clicks.clone();
        let mut router = Router::new(backend);
        router.snapshot = Some(router.backend.snapshot.clone());

        let response = router
            .request(request("click", json!({"target": {"x": 10.0, "y": 10.0}})))
            .unwrap();

        let result = refusal(&response);
        assert_eq!(result["success"], json!(false));
        assert_eq!(result["strategy"], json!("refused"));
        assert_eq!(result["deliveryPolicy"], json!("backgroundOnly"));
        assert_eq!(result["delivery"], Value::Null);
        assert_eq!(result["dispatchSuccess"], json!(false));
        // The fake backend advertises no capabilities, so global input is absent rather than
        // merely withheld: the caller must not be told to opt in to something that cannot happen.
        assert_eq!(result["refusal"]["reason"], json!("noDeliveryCandidate"));
        assert_eq!(result["refusal"]["requiredRung"], json!("foreground"));
        assert_eq!(result["refusal"]["capability"], json!("globalInput"));
        assert_eq!(*clicks.borrow(), 0);
    }

    #[test]
    fn keyboard_refuses_without_a_backend_call() {
        let mut router = Router::new(backend(vec![], None));

        let response = router
            .request(request("keyboard", json!({"text": "x"})))
            .unwrap();

        let result = refusal(&response);
        assert_eq!(result["dispatchSuccess"], json!(false));
        assert_eq!(result["refusal"]["capability"], json!("globalInput"));
    }

    /// A backend that advertises global input and can prove foreground activation.
    fn transactional_backend() -> FakeBackend {
        let mut backend = backend(vec![], None);
        backend.pointer_capability_usable = true;
        backend.foreground_transaction = true;
        backend
    }

    #[test]
    fn a_backend_that_cannot_prove_activation_never_offers_the_rung() {
        let mut backend = backend(vec![], None);
        backend.pointer_capability_usable = true;
        let _handle = backend.snapshot.handle(0);
        let clicks = backend.clicks.clone();
        let mut router = Router::new(backend);
        router.snapshot = Some(router.backend.snapshot.clone());

        for policy in ["backgroundOnly", "foregroundPermitted"] {
            let response = router
                .request(request(
                    "click",
                    json!({"target": {"x": 10.0, "y": 10.0}, "deliveryPolicy": policy}),
                ))
                .unwrap();
            let result = refusal(&response);
            assert_eq!(
                result["refusal"]["reason"],
                json!("noDeliveryCandidate"),
                "{policy}"
            );
            assert!(
                result["refusal"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("prove that activation"),
                "{policy}: {}",
                result["refusal"]["message"]
            );
            assert_eq!(result["dispatchSuccess"], json!(false), "{policy}");
        }
        assert_eq!(*clicks.borrow(), 0);
    }

    #[test]
    fn a_transactional_backend_makes_the_foreground_rung_an_opt_in() {
        let backend = transactional_backend();
        let _handle = backend.snapshot.handle(0);
        let clicks = backend.clicks.clone();
        let activations = backend.activations.clone();
        let frontmost = backend.frontmost.clone();
        let mut router = Router::new(backend);
        router.snapshot = Some(router.backend.snapshot.clone());

        let refused = router
            .request(request("click", json!({"target": {"x": 10.0, "y": 10.0}})))
            .unwrap();
        let result = refusal(&refused);
        assert_eq!(result["refusal"]["reason"], json!("foregroundNotPermitted"));
        assert_eq!(*clicks.borrow(), 0);
        assert!(activations.borrow().is_empty());

        let permitted = router
            .request(request(
                "click",
                json!({"target": {"x": 10.0, "y": 10.0},
                    "app": "App",
                    "deliveryPolicy": "foregroundPermitted"
                }),
            ))
            .unwrap();
        let JsonRpcResponse::Success(success) = permitted else {
            panic!("an opted-in click dispatches")
        };
        assert_eq!(success.result["delivery"], json!("foreground"));
        assert_eq!(success.result["dispatchSuccess"], json!(true));
        assert_eq!(success.result["refusal"], Value::Null);
        assert_eq!(*clicks.borrow(), 1);
        // Captured, activated, proved, dispatched once, and handed back.
        assert_eq!(success.result["foreground"]["priorApp"], json!("Prior"));
        assert_eq!(
            success.result["foreground"]["alreadyFrontmost"],
            json!(false)
        );
        assert_eq!(
            success.result["foreground"]["activationProved"],
            json!(true)
        );
        assert_eq!(success.result["foreground"]["restored"], json!(true));
        // Activated by the identity the backend answers with, not the display name the request
        // carried: the two are different strings, and only one of them can be compared or raised.
        assert_eq!(
            *activations.borrow(),
            vec![APP_IDENTITY.to_string(), "Prior".to_string()]
        );
        assert_eq!(frontmost.borrow().as_deref(), Some("Prior"));
    }

    #[test]
    fn foreground_escalation_refuses_without_dispatching_when_activation_is_not_proved() {
        let backend = transactional_backend();
        backend
            .refuses_activation
            .borrow_mut()
            .push(APP_IDENTITY.into());
        let _handle = backend.snapshot.handle(0);
        let clicks = backend.clicks.clone();
        let frontmost = backend.frontmost.clone();
        let mut router = Router::new(backend);
        router.snapshot = Some(router.backend.snapshot.clone());

        let response = router
            .request(request(
                "click",
                json!({"target": {"x": 10.0, "y": 10.0},
                    "app": "App",
                    "deliveryPolicy": "foregroundPermitted"
                }),
            ))
            .unwrap();

        let result = refusal(&response);
        assert_eq!(result["refusal"]["reason"], json!("activationNotProved"));
        assert_eq!(result["dispatchSuccess"], json!(false));
        assert_eq!(result["delivery"], Value::Null);
        // Posting global input at this moment would send it wherever the user is working.
        assert_eq!(*clicks.borrow(), 0);
        assert_eq!(frontmost.borrow().as_deref(), Some("Prior"));
    }

    #[test]
    fn a_failed_hand_back_is_reported_and_does_not_fail_a_verified_action() {
        let backend = transactional_backend();
        backend.refuses_activation.borrow_mut().push("Prior".into());
        let _handle = backend.snapshot.handle(0);
        let clicks = backend.clicks.clone();
        let mut router = Router::new(backend);
        router.snapshot = Some(router.backend.snapshot.clone());

        let response = router
            .request(request(
                "click",
                json!({"target": {"x": 10.0, "y": 10.0},
                    "app": "App",
                    "deliveryPolicy": "foregroundPermitted"
                }),
            ))
            .unwrap();

        let JsonRpcResponse::Success(success) = response else {
            panic!("the dispatch happened, so this is an action result")
        };
        assert_eq!(success.result["dispatchSuccess"], json!(true));
        assert_eq!(success.result["delivery"], json!("foreground"));
        assert_eq!(success.result["foreground"]["restored"], json!(false));
        // The unverified action still fails for its own reason; cleanup is reported independently.
        assert_eq!(success.result["success"], json!(false));
        assert_eq!(*clicks.borrow(), 1);

        // Asserted again with verification satisfied to show that failed cleanup does not downgrade
        // the action. The first dispatch left the target forward,
        // so the foreground is put back by hand first: a target that already holds it activates
        // nothing and has nothing to restore, which is a different case than the one under test.
        *router.backend.frontmost.borrow_mut() = Some("Prior".into());
        let candidate = DeliveryCandidate::available(
            DeliveryRung::Foreground,
            DeliveryCapability::GlobalInput,
            "XTest pointer",
        );
        let verified = router
            .foreground_dispatch(
                ForegroundDispatch {
                    policy: DeliveryPolicy::ForegroundPermitted,
                    candidate: &candidate,
                    target: ForegroundTarget::Application(APP_IDENTITY),
                    restores_pointer: false,
                    posted: None,
                    verification: json!({"verified": true, "observed": "anything"}),
                    resolution: None,
                },
                |backend| backend.pointer_click((10.0, 10.0)),
            )
            .expect("a proved activation dispatches");
        assert_eq!(verified["foreground"]["restored"], json!(false));
        assert_eq!(verified["dispatchSuccess"], json!(true));
        assert_eq!(
            verified["success"],
            json!(true),
            "a verified foreground action succeeds while failed cleanup remains reported"
        );
    }

    #[test]
    fn an_opted_in_click_puts_the_pointer_back_where_it_found_it() {
        // XTest moves the real cursor, so a click that lands but leaves the pointer in the target
        // has taken something from the user it did not give back.
        let backend = transactional_backend();
        let _handle = backend.snapshot.handle(0);
        let pointer = backend.pointer.clone();
        let frontmost = backend.frontmost.clone();
        let mut router = Router::new(backend);
        router.snapshot = Some(router.backend.snapshot.clone());

        let response = router
            .request(request(
                "click",
                json!({"target": {"x": 10.0, "y": 10.0},
                    "app": "App",
                    "deliveryPolicy": "foregroundPermitted"
                }),
            ))
            .unwrap();

        let JsonRpcResponse::Success(success) = response else {
            panic!("an opted-in click dispatches")
        };
        assert_eq!(success.result["delivery"], json!("foreground"));
        assert_eq!(success.result["foreground"]["pointerRestored"], json!(true));
        assert_eq!(success.result["foreground"]["restored"], json!(true));
        // Both halves of the session are as the user left them.
        assert_eq!(*pointer.borrow(), POINTER_ORIGIN);
        assert_eq!(frontmost.borrow().as_deref(), Some("Prior"));
        // What the transaction kept is its own promise, and that is not the whole of success.
        // See the dedicated case below.
        assert_eq!(success.result["dispatchSuccess"], json!(true));
        assert_eq!(success.result["success"], json!(false));
    }

    #[test]
    fn a_restored_session_is_not_by_itself_goal_success() {
        // The foreground rung's own condition and the action's verification are separate, and this
        // rung is where they are most easily confused: a transaction that captured, activated,
        // proved and dispatched has done everything the rung promised, and still knows nothing
        // about whether the target acted on the events XTest posted. The reported hand-back does
        // not supply that missing verification. `click`
        // declares no postcondition, so nothing here can say that it did.
        let backend = transactional_backend();
        let _handle = backend.snapshot.handle(0);
        let clicks = backend.clicks.clone();
        let mut router = Router::new(backend);
        router.snapshot = Some(router.backend.snapshot.clone());

        let response = router
            .request(request(
                "click",
                json!({"target": {"x": 10.0, "y": 10.0},
                    "app": "App",
                    "deliveryPolicy": "foregroundPermitted"
                }),
            ))
            .unwrap();

        let JsonRpcResponse::Success(success) = response else {
            panic!("an opted-in click dispatches")
        };
        assert_eq!(*clicks.borrow(), 1, "the events went out");
        assert_eq!(success.result["foreground"]["restored"], json!(true));
        assert_eq!(success.result["dispatchSuccess"], json!(true));
        assert_eq!(success.result["dispatch"]["success"], json!(true));
        assert_eq!(
            success.result["success"],
            json!(false),
            "a dispatch that verified nothing is not a successful action, however cleanly the \
             session was handed back"
        );
        assert_eq!(
            success.result["verification"]["reason"],
            json!("click has no declared postcondition"),
            "the caller is told what is missing rather than left to infer it"
        );
    }

    #[test]
    fn foreground_keyboard_reports_an_unobservable_settlement_without_a_focus_reader() {
        // AT-SPI's focused text is not read yet, so the input barrier can only wait its floor,
        // and says so rather than claiming an effect it never saw.
        let mut router = Router::new(transactional_backend());
        let candidate = DeliveryCandidate::available(
            DeliveryRung::Foreground,
            DeliveryCapability::GlobalInput,
            "XTest keyboard",
        );
        let result = router
            .foreground_dispatch(
                ForegroundDispatch {
                    policy: DeliveryPolicy::ForegroundPermitted,
                    candidate: &candidate,
                    target: ForegroundTarget::Application(APP_IDENTITY),
                    restores_pointer: false,
                    posted: Some(PostedInput::Text("x")),
                    verification: json!({"verified": false}),
                    resolution: None,
                },
                |backend| {
                    backend.keyboard(
                        &AppQuery {
                            process_id: None,
                            name: Some("App".into()),
                            identifier: None,
                        },
                        KeyboardIntent::Text("x"),
                    )
                },
            )
            .expect("a proved activation dispatches");
        assert_eq!(result["inputSettlement"]["status"], json!("unobservable"));
        assert_eq!(result["inputSettlement"]["reads"], json!(0));
        assert_eq!(result["dispatchSuccess"], json!(true));
    }

    #[test]
    fn a_verified_goal_is_what_makes_a_foreground_dispatch_successful() {
        // The other half of the same rule, so the assertion above cannot be satisfied by a
        // `success` that is simply hardwired false. A postcondition that verified promotes the
        // action, and the transaction's own condition still gates it.
        let mut router = Router::new(transactional_backend());
        let candidate = DeliveryCandidate::available(
            DeliveryRung::Foreground,
            DeliveryCapability::GlobalInput,
            "XTest pointer",
        );

        let promoted = router
            .foreground_dispatch(
                ForegroundDispatch {
                    policy: DeliveryPolicy::ForegroundPermitted,
                    candidate: &candidate,
                    target: ForegroundTarget::Application(APP_IDENTITY),
                    restores_pointer: false,
                    posted: None,
                    verification: json!({"verified": true, "observed": "anything"}),
                    resolution: None,
                },
                |backend| {
                    backend.keyboard(
                        &AppQuery {
                            process_id: None,
                            name: Some("App".into()),
                            identifier: None,
                        },
                        KeyboardIntent::Text("x"),
                    )
                },
            )
            .expect("a proved activation dispatches");

        assert_eq!(promoted["success"], json!(true));
        assert_eq!(promoted["dispatchSuccess"], json!(true));
        assert_eq!(promoted["foreground"]["restored"], json!(true));
    }

    #[test]
    fn keyboard_reports_no_pointer_to_restore_rather_than_a_restoration() {
        // null means the dispatch never moved the cursor. Reporting `true` would claim a
        // restoration that never happened, and `false` would claim a failure that never happened.
        let mut router = Router::new(transactional_backend());

        let response = router
            .request(request(
                "keyboard",
                json!({
                    "key": "Return",
                    "app": "App",
                    "deliveryPolicy": "foregroundPermitted"
                }),
            ))
            .unwrap();

        let JsonRpcResponse::Success(success) = response else {
            panic!("an opted-in keystroke dispatches")
        };
        assert_eq!(success.result["delivery"], json!("foreground"));
        assert_eq!(success.result["foreground"]["pointerRestored"], Value::Null);
        // Nothing to put back is not the same as nothing to prove: keyboard input declares no
        // postcondition either, so the dispatch is evidence and the action is unverified.
        assert_eq!(success.result["dispatchSuccess"], json!(true));
        assert_eq!(success.result["success"], json!(false));
    }

    #[test]
    fn a_backend_that_cannot_read_the_foreground_dispatches_nothing() {
        // Not the same as nothing being frontmost. A backend that cannot read what holds the
        // foreground cannot promise to give it back, so it must not take it in the first place.
        let mut backend = transactional_backend();
        backend.foreground_readable = false;
        let _handle = backend.snapshot.handle(0);
        let clicks = backend.clicks.clone();
        let activations = backend.activations.clone();
        let mut router = Router::new(backend);
        router.snapshot = Some(router.backend.snapshot.clone());

        let response = router
            .request(request(
                "click",
                json!({"target": {"x": 10.0, "y": 10.0},
                    "app": "App",
                    "deliveryPolicy": "foregroundPermitted"
                }),
            ))
            .unwrap();

        let result = refusal(&response);
        assert_eq!(result["refusal"]["reason"], json!("activationNotProved"));
        assert_eq!(result["dispatchSuccess"], json!(false));
        assert_eq!(result["delivery"], Value::Null);
        assert_eq!(*clicks.borrow(), 0);
        assert!(activations.borrow().is_empty());
    }

    #[test]
    fn a_pointer_that_cannot_be_put_back_fails_the_click_and_keeps_the_evidence() {
        let mut backend = transactional_backend();
        backend.refuses_pointer_move = true;
        let _handle = backend.snapshot.handle(0);
        let clicks = backend.clicks.clone();
        let frontmost = backend.frontmost.clone();
        let mut router = Router::new(backend);
        router.snapshot = Some(router.backend.snapshot.clone());

        let response = router
            .request(request(
                "click",
                json!({"target": {"x": 10.0, "y": 10.0},
                    "app": "App",
                    "deliveryPolicy": "foregroundPermitted"
                }),
            ))
            .unwrap();

        let JsonRpcResponse::Success(success) = response else {
            panic!("the dispatch happened, so this is an action result")
        };
        assert_eq!(success.result["dispatchSuccess"], json!(true));
        assert_eq!(success.result["delivery"], json!("foreground"));
        assert_eq!(
            success.result["foreground"]["pointerRestored"],
            json!(false)
        );
        // The window came back and the events went out; the cursor did not, so the action failed.
        assert_eq!(success.result["foreground"]["restored"], json!(true));
        assert_eq!(success.result["success"], json!(false));
        assert_eq!(*clicks.borrow(), 1);
        assert_eq!(frontmost.borrow().as_deref(), Some("Prior"));
    }

    #[test]
    fn an_aimed_keystroke_activates_the_application_the_request_named() {
        // The request carries a display name; the backend answers and activates by its own
        // identity. A router that passed the name straight through would compare two strings that
        // can never be equal and refuse every aimed keystroke.
        for naming in [json!({"app": "App"}), json!({"identifier": APP_IDENTITY})] {
            let backend = transactional_backend();
            let keystrokes = backend.keystrokes.clone();
            let activations = backend.activations.clone();
            let frontmost = backend.frontmost.clone();
            let mut router = Router::new(backend);

            let mut params = naming.as_object().unwrap().clone();
            params.insert("text".into(), json!("x"));
            params.insert("deliveryPolicy".into(), json!("foregroundPermitted"));
            let response = router
                .request(request("keyboard", Value::Object(params)))
                .unwrap();

            let JsonRpcResponse::Success(success) = response else {
                panic!("an aimed keystroke dispatches: {naming}")
            };
            assert_eq!(success.result["delivery"], json!("foreground"), "{naming}");
            assert_eq!(
                success.result["foreground"]["activationProved"],
                json!(true),
                "{naming}"
            );
            assert_eq!(*keystrokes.borrow(), 1, "{naming}");
            assert_eq!(
                *activations.borrow(),
                vec![APP_IDENTITY.to_string(), "Prior".to_string()],
                "{naming}"
            );
            assert_eq!(frontmost.borrow().as_deref(), Some("Prior"), "{naming}");
        }
    }

    #[test]
    fn a_keystroke_aimed_at_an_unknown_application_never_falls_through_to_the_frontmost() {
        // Posting these keystrokes at whatever the user is working in, having been asked for an
        // application that could not be found, is the worst available answer.
        let backend = transactional_backend();
        let keystrokes = backend.keystrokes.clone();
        let activations = backend.activations.clone();
        let mut router = Router::new(backend);

        let response = router
            .request(request(
                "keyboard",
                json!({
                    "app": "Nothing By That Name",
                    "text": "x",
                    "deliveryPolicy": "foregroundPermitted"
                }),
            ))
            .unwrap();

        let result = refusal(&response);
        assert_eq!(
            result["refusal"]["reason"],
            json!("targetIdentityUnavailable")
        );
        assert_eq!(result["dispatchSuccess"], json!(false));
        assert_eq!(*keystrokes.borrow(), 0);
        assert!(activations.borrow().is_empty());
    }

    #[test]
    fn a_keystroke_naming_no_application_addresses_the_frontmost_without_activating() {
        // The one case where dispatching without activation is correct: the caller asked for
        // whatever holds the foreground, so there is nothing to bring forward and nothing to undo.
        let backend = transactional_backend();
        let keystrokes = backend.keystrokes.clone();
        let activations = backend.activations.clone();
        let mut router = Router::new(backend);

        let response = router
            .request(request(
                "keyboard",
                json!({"text": "x", "deliveryPolicy": "foregroundPermitted"}),
            ))
            .unwrap();

        let JsonRpcResponse::Success(success) = response else {
            panic!("an unaimed keystroke dispatches")
        };
        assert_eq!(success.result["delivery"], json!("foreground"));
        assert_eq!(
            success.result["foreground"]["alreadyFrontmost"],
            json!(true)
        );
        assert_eq!(*keystrokes.borrow(), 1);
        assert!(activations.borrow().is_empty());
    }

    #[test]
    fn a_keyboard_request_naming_both_intents_is_a_transport_error() {
        // text is entered literally and key names a keystroke: `End` is three characters as one
        // and a single key as the other, so a request carrying both has not said what it wants.
        let mut router = Router::new(transactional_backend());

        let response = router
            .request(request(
                "keyboard",
                json!({"text": "End", "key": "End", "deliveryPolicy": "foregroundPermitted"}),
            ))
            .unwrap();

        let JsonRpcResponse::Failure(failure) = response else {
            panic!("an ambiguous keyboard request is malformed, not refused")
        };
        assert_eq!(failure.error.code, -32602);
    }

    #[test]
    fn an_unresolvable_target_is_a_transport_error_not_a_delivery_refusal() {
        // A refusal means the request was well formed and the target resolved. A target that is
        // absent, malformed, or stale never gets that far, so it stays a JSON-RPC error even under
        // the default policy where the rung would have been refused anyway.
        let backend = backend(vec![], None);
        let clicks = backend.clicks.clone();
        let mut router = Router::new(backend);
        router.snapshot = Some(router.backend.snapshot.clone());

        for target in [json!("s999:42"), json!("not-a-handle"), Value::Null] {
            let response = router
                .request(request("click", json!({"target": target})))
                .unwrap();
            let JsonRpcResponse::Failure(failure) = response else {
                panic!("an unresolvable target is a transport error, not a refusal: {target}")
            };
            assert!(failure.error.code < 0, "{target}");
        }
        assert_eq!(*clicks.borrow(), 0);
    }

    #[test]
    fn a_malformed_keyboard_request_is_a_transport_error_not_a_delivery_refusal() {
        let mut router = Router::new(backend(vec![], None));

        let response = router.request(request("keyboard", json!({}))).unwrap();

        let JsonRpcResponse::Failure(failure) = response else {
            panic!("a keyboard request with no intent is malformed, not refused")
        };
        assert_eq!(failure.error.code, -32602);
    }

    #[test]
    fn unknown_semantic_names_fail_closed_without_backend_dispatch() {
        let backend = backend(vec![], Some("before"));
        let focuses = backend.focuses.clone();
        let value = backend.value.clone();
        let mut router = Router::new(backend);

        for (method, params) in [
            (
                "invoke",
                json!({"target": {"app": "App", "name": "Button"}, "name": "Invoke"}),
            ),
            (
                "type",
                json!({"target": {"app": "App", "name": "Field"}, "value": "after"}),
            ),
        ] {
            let response = router.request(request(method, params)).unwrap();
            let JsonRpcResponse::Failure(failure) = response else {
                panic!("{method} must fail for an unknown semantic name")
            };
            assert_eq!(failure.error.code, -32002, "{method}");
            assert_eq!(
                failure
                    .error
                    .data
                    .as_ref()
                    .and_then(|v| v["status"].as_str()),
                Some("missing")
            );
        }
        assert_eq!(*focuses.borrow(), 0);
        assert_eq!(value.borrow().as_deref(), Some("before"));
    }

    #[test]
    fn an_unknown_policy_fails_before_resolution_or_dispatch() {
        let backend = backend(vec![], None);
        let _handle = backend.snapshot.handle(0);
        let clicks = backend.clicks.clone();
        let focuses = backend.focuses.clone();
        let mut router = Router::new(backend);
        router.snapshot = Some(router.backend.snapshot.clone());

        for method in ["click", "type", "keyboard", "invoke"] {
            let response = router
                .request(request(
                    method,
                    json!({"target": {"x": 10.0, "y": 10.0},
                        "name": "Invoke",
                        "value": "x",
                        "text": "x",
                        "deliveryPolicy": "whateverItTakes"
                    }),
                ))
                .unwrap();
            let JsonRpcResponse::Failure(failure) = response else {
                panic!("{method} must reject an unknown policy")
            };
            assert_eq!(failure.error.code, -32602, "{method}");
            assert!(
                failure.error.message.contains("deliveryPolicy"),
                "{method}: {}",
                failure.error.message
            );
        }
        assert_eq!(*clicks.borrow(), 0);
        assert_eq!(*focuses.borrow(), 0);
    }

    #[test]
    fn waits_poll_captures_and_report_satisfied_and_timeout_results() {
        let backend = backend(vec![], Some("Ready"));
        *backend.value_reads.borrow_mut() = vec![Some("Loading".into()), Some("Ready".into())];
        let mut router = Router::new(backend);
        let look = router
            .request(request("look", json!({"app":"App","screenshot":false})))
            .unwrap();
        assert!(matches!(look, JsonRpcResponse::Success(_)));

        let value = router
            .request(request(
                "wait_for_value",
                json!({
                    "target":{"app":"App","name":"root"},
                    "equals":"Ready",
                    "timeoutMs":100,
                    "intervalMs":10
                }),
            ))
            .unwrap();
        let JsonRpcResponse::Success(value) = value else {
            panic!()
        };
        assert_eq!(value.result["wait"]["success"], true);
        assert_eq!(value.result["wait"]["matched"]["field"], "value");
        assert!(router.backend.value_reads.borrow().is_empty());

        let timeout = router
            .request(request(
                "wait_for_value",
                json!({
                    "target":{"app":"App","name":"root"},
                    "contains":"never",
                    "timeoutMs":0,
                    "intervalMs":10
                }),
            ))
            .unwrap();
        let JsonRpcResponse::Success(timeout) = timeout else {
            panic!()
        };
        assert_eq!(timeout.result["wait"]["success"], false);
        assert_eq!(timeout.result["wait"]["status"], "predicate_timeout");

        let stable = router
            .request(request(
                "wait_for_stability",
                json!({"app":"App","stableMs":0,"timeoutMs":0,"intervalMs":10}),
            ))
            .unwrap();
        let JsonRpcResponse::Success(stable) = stable else {
            panic!()
        };
        assert_eq!(stable.result["wait"]["success"], true);

        let changed = router
            .request(request(
                "wait_for_stability",
                json!({"app":"App","condition":"changed","timeoutMs":0,"intervalMs":10}),
            ))
            .unwrap();
        let JsonRpcResponse::Success(changed) = changed else {
            panic!()
        };
        assert_eq!(changed.result["wait"]["success"], false);
        assert_eq!(changed.result["wait"]["status"], "timeout");
    }

    #[test]
    fn wait_for_value_matches_every_available_readable_state_field() {
        let mut backend = backend(vec![], None);
        let root = &mut backend.snapshot.app.windows[0].root;
        root.title = Some("Window title".into());
        root.description = Some("Helpful description".into());
        root.identifier = Some("stable-id".into());
        let mut router = Router::new(backend);
        let look = router
            .request(request("look", json!({"app":"App","screenshot":false})))
            .unwrap();
        assert!(matches!(look, JsonRpcResponse::Success(_)));

        for (predicate, field) in [
            (json!({"equals":"Window title"}), "title"),
            (json!({"contains":"description"}), "description"),
            (json!({"matches":"stable-.+"}), "identifier"),
        ] {
            let mut params = predicate.as_object().unwrap().clone();
            params.insert("target".into(), json!({"app":"App","name":"window-title"}));
            params.insert("timeoutMs".into(), json!(0));
            params.insert("intervalMs".into(), json!(10));
            let response = router
                .request(request("wait_for_value", Value::Object(params)))
                .unwrap();
            let JsonRpcResponse::Success(success) = response else {
                panic!()
            };
            assert_eq!(
                success.result["wait"]["success"], true,
                "{:?}",
                success.result
            );
            assert_eq!(success.result["wait"]["matched"]["field"], field);
        }
    }

    #[test]
    fn waits_validate_predicates_patterns_and_durations_before_polling() {
        assert_eq!(
            bounded_ms(&Map::new(), "stableMs", 300, 0, 10_000).unwrap(),
            Duration::from_millis(300)
        );
        assert_eq!(
            bounded_ms(
                json!({"stableMs": 50_000}).as_object().unwrap(),
                "stableMs",
                300,
                0,
                10_000,
            )
            .unwrap(),
            Duration::from_millis(10_000)
        );

        let mut router = Router::new(backend(vec![], None));
        let condition = router
            .request(request(
                "wait_for_stability",
                json!({"app":"App","condition":7,"timeoutMs":0,"intervalMs":10}),
            ))
            .unwrap();
        let JsonRpcResponse::Failure(condition) = condition else {
            panic!()
        };
        assert_eq!(condition.error.code, -32602);

        for params in [
            json!({"target":{"app":"App","name":"root"},"timeoutMs":0}),
            json!({"target":{"app":"App","name":"root"},"equals":"x","contains":"x","timeoutMs":0}),
            json!({"target":{"app":"App","name":"root"},"matches":"[","timeoutMs":0}),
            json!({"target":{"app":"App","name":"root"},"equals":"x","timeoutMs":-1}),
        ] {
            let response = router.request(request("wait_for_value", params)).unwrap();
            let JsonRpcResponse::Failure(failure) = response else {
                panic!()
            };
            assert_eq!(failure.error.code, -32602);
        }
    }

    #[test]
    fn invalid_json_is_parse_error() {
        let e = parse_request("{").unwrap_err();
        let JsonRpcResponse::Failure(e) = e else {
            panic!()
        };
        assert_eq!(e.error.code, -32700);
    }
    #[test]
    fn obsolete_locator_target_is_rejected_without_dispatch() {
        let mut router = Router::new(backend(vec![node("same"), node("same")], None));
        let response = router
            .request(request(
                "invoke",
                json!({"target":{"app":"App","locator":{"role":"Button"}},"name":"Invoke"}),
            ))
            .unwrap();
        let JsonRpcResponse::Failure(error) = response else {
            panic!()
        };
        assert_eq!(error.error.code, -32602);
        assert_eq!(error.error.message, axon_core::SEMANTIC_TARGET_GUIDANCE);
        assert_eq!(*router.backend.clicks.borrow(), 0);
    }
    #[test]
    fn axn_locator_matching_nothing_fails_closed_without_dispatch() {
        let backend = backend(vec![], Some("ready now"));
        let clicks = backend.clicks.clone();
        let focuses = backend.focuses.clone();
        let mut router = Router::new(backend);
        let actions = json!([{
            "tool": "invoke",
            "name": "Invoke",
            "target": {"app": "App", "name": "missing", "locator": {"role": "definitely-missing"}}
        }]);

        let response = router
            .request(request("run", json!({"actions": actions})))
            .unwrap();
        let JsonRpcResponse::Success(success) = response else {
            panic!("the .axn run itself returns a batch result")
        };
        let batch = &success.result["batch"];
        assert_eq!(batch["success"], json!(false));
        assert_eq!(batch["trace"].as_array().unwrap().len(), 1);
        let error = batch["trace"][0]["error"].as_str().unwrap();
        assert!(
            error.starts_with("no element matches the locator for App / missing (0 candidates"),
            "{error}"
        );
        assert_eq!(*clicks.borrow(), 0);
        assert_eq!(*focuses.borrow(), 0);
    }
    #[test]
    fn axn_v1_handle_facts_are_rejected_at_the_public_run_boundary() {
        let backend = backend(vec![], Some("ready now"));
        let handle = backend.snapshot.handle(0).0;
        let mut router = Router::new(backend);
        let path = std::env::temp_dir().join(format!("axon-v1-{}.axn", std::process::id()));
        std::fs::write(
            &path,
            format!("version: 1\nactions:\n- tool: invoke\n  target: {handle}\n  expects:\n  - id: ready\n    kind: value\n    target: {handle}\n"),
        )
        .unwrap();
        let response = router
            .request(request("run", json!({"path":path})))
            .unwrap();
        std::fs::remove_file(path).unwrap();
        let JsonRpcResponse::Failure(failure) = response else {
            panic!("v1 replay unexpectedly succeeded")
        };
        assert_eq!(failure.error.code, -32602);
        assert!(
            failure
                .error
                .message
                .contains("version 1 targets are obsolete")
        );
    }

    /// The pixel rung's router half: which rung an action takes, what a refusal names, and what a
    /// delivered result reports. Every case here runs against a fake, because the decision is the
    /// part that is the same on any machine — the X11 conversation underneath it is exercised by
    /// `tests/x11_pixel.rs` against a real server.
    mod pixel_rung {
        use super::*;
        use crate::pixel::{PixelAction, Toolkit};

        /// A backend whose click plan is bound, and which can also reach the foreground rung, so
        /// each case shows the pixel rung being *chosen* rather than being all that was left.
        fn bound_backend(aimed: bool) -> FakeBackend {
            let backend = transactional_backend();
            let plan = Ok(PixelPlan::Bound(Box::new(pixel_target(aimed))));
            *backend.click_plan.borrow_mut() = plan.clone();
            *backend.keyboard_plan.borrow_mut() = plan;
            backend
        }

        fn router_for(backend: FakeBackend) -> Router<FakeBackend> {
            let mut router = Router::new(backend);
            router.snapshot = Some(router.backend.snapshot.clone());
            router
        }

        #[test]
        fn a_bound_click_takes_the_pixel_rung_under_the_default_policy() {
            let backend = bound_backend(true);
            let _handle = backend.snapshot.handle(0);
            let clicks = backend.clicks.clone();
            let activations = backend.activations.clone();
            let dispatches = backend.pixel_dispatches.clone();
            let mut router = router_for(backend);

            let response = router
                .request(request("click", json!({"target": {"x": 10.0, "y": 10.0}})))
                .unwrap();

            let result = refusal(&response);
            assert_eq!(result["delivery"], json!("pixel"));
            assert_eq!(result["dispatchSuccess"], json!(true));
            // Delivered, and not thereby successful. See the dedicated case below.
            assert_eq!(result["success"], json!(false));
            assert_eq!(result["deliveryPolicy"], json!("backgroundOnly"));
            assert_eq!(result["refusal"], Value::Null);
            // The rung is defined by what it does not do, so the two things it must not have
            // touched are asserted rather than assumed.
            assert_eq!(*clicks.borrow(), 0, "the pixel rung is not XTest");
            assert!(
                activations.borrow().is_empty(),
                "the pixel rung activates nothing"
            );
            assert_eq!(dispatches.borrow().len(), 1);
            // A caller who resolved a target still gets the resolution back, exactly as at the
            // foreground rung.
            assert_eq!(result["resolution"]["status"], json!("unique"));
        }

        #[test]
        fn a_delivered_result_reports_the_window_the_transform_and_the_measurement() {
            let backend = bound_backend(true);
            let _handle = backend.snapshot.handle(0);
            let mut router = router_for(backend);

            let response = router
                .request(request("click", json!({"target": {"x": 10.0, "y": 10.0}})))
                .unwrap();

            let result = refusal(&response);
            let window = &result["targetWindow"];
            assert_eq!(window["nativeWindowHandle"], json!("0x00600003"));
            assert_eq!(window["windowOrigin"], json!({"x": 100.0, "y": 80.0}));
            assert_eq!(window["windowPoint"], json!({"x": 10.0, "y": 10.0}));
            assert_eq!(window["sourceCoordinateSpace"], json!("screen"));
            // The signature that authorized this, and the delivery variant it was measured under:
            // a dispatch into someone's window should say on what evidence it was allowed.
            assert_eq!(window["toolkit"], json!("Chromium"));
            assert_eq!(window["toolkitVersion"], json!("1.0"));
            assert_eq!(window["deliveryVariant"], json!("targeted"));
            assert_eq!(window["measuredBy"], json!("a fixture citation"));
            let background = &result["backgroundDelivery"];
            assert_eq!(background["targetProcessIdentifier"], json!(4242));
            assert_eq!(background["frontmostAppUnchanged"], json!(true));
            assert_eq!(background["inputFocusUnchanged"], json!(true));
            assert_eq!(background["pointerUnchanged"], json!(true));
            // Delivered is not verified. The contract is explicit that acceptance is evidence and
            // that goal success needs a readback or a declared postcondition.
            assert_eq!(result["verification"]["verified"], json!(false));
        }

        #[test]
        fn a_clean_delivery_is_dispatch_evidence_and_not_goal_success() {
            // The distinction this rung exists inside. `XSendEvent` reports success as soon as the
            // X server accepts the request, and every event it carries is flagged `send_event`,
            // which a toolkit may drop in silence — so a completed delivery proves the events
            // reached the target and never proves the application acted. Neither `click` nor
            // `keyboard` declares a postcondition, so nothing here verifies the goal and `success`
            // says so.
            //
            // Collapsing the two would hollow out the acceptance table's whole defence: a future
            // Chromium that began filtering these events is undetectable by signature, and would
            // otherwise produce an accepted send, intact invariants, and a report that the
            // caller's click had worked.
            let backend = bound_backend(true);
            let _handle = backend.snapshot.handle(0);
            let dispatches = backend.pixel_dispatches.clone();
            let mut router = router_for(backend);

            let response = router
                .request(request("click", json!({"target": {"x": 10.0, "y": 10.0}})))
                .unwrap();

            let result = refusal(&response);
            assert_eq!(dispatches.borrow().len(), 1, "the events were delivered");
            assert_eq!(result["dispatchSuccess"], json!(true));
            assert_eq!(result["dispatch"]["success"], json!(true));
            assert_eq!(
                result["success"],
                json!(false),
                "a delivered dispatch that verified nothing is not a successful action"
            );
            assert_eq!(result["verification"]["verified"], json!(false));
            assert_eq!(
                result["verification"]["reason"],
                json!("click has no declared postcondition"),
                "the caller is told what is missing rather than left to infer it"
            );
        }

        #[test]
        fn a_verified_goal_is_what_makes_a_pixel_dispatch_successful() {
            // The other half of the same rule, so the assertion above cannot be satisfied by a
            // `success` that is simply hardwired false. A postcondition that verified promotes the
            // action, and the rung's own invariants still gate it.
            let backend = bound_backend(true);
            let _handle = backend.snapshot.handle(0);
            let mut router = router_for(backend);

            let response = router
                .request(request("click", json!({"target": {"x": 10.0, "y": 10.0}})))
                .unwrap();
            let delivered = refusal(&response).clone();

            let verified = json!({"verified": true, "observed": "anything"});
            let candidate = DeliveryCandidate::available(
                DeliveryRung::Pixel,
                DeliveryCapability::BackgroundPixelInput,
                PIXEL_MECHANISM,
            );
            let promoted = router
                .dispatch_pixel(
                    DeliveryPolicy::BackgroundOnly,
                    &candidate,
                    &pixel_target(true),
                    PointerContract::Asserted,
                    verified,
                    |backend, target| backend.dispatch_pixel_click(target),
                )
                .expect("a bound target dispatches");

            assert_eq!(delivered["success"], json!(false));
            assert_eq!(promoted["success"], json!(true));
            assert_eq!(promoted["dispatchSuccess"], json!(true));
        }

        #[test]
        fn a_dispatch_that_moved_the_focus_is_not_a_background_delivery() {
            // Qt's click is refused by the acceptance table for exactly this, and the table is the
            // defence. This is the backstop underneath it: a toolkit that acts on a delivered
            // event by asking to be activated does not get to have that reported as success.
            let backend = bound_backend(true);
            *backend.pixel_result.borrow_mut() = Ok(PixelDispatch {
                complete: true,
                partial: None,
                frontmost_unchanged: true,
                input_focus_unchanged: false,
                pointer_unchanged: true,
            });
            let _handle = backend.snapshot.handle(0);
            let mut router = router_for(backend);

            let response = router
                .request(request("click", json!({"target": {"x": 10.0, "y": 10.0}})))
                .unwrap();

            let result = refusal(&response);
            assert_eq!(result["delivery"], json!("pixel"));
            // The evidence that the events were delivered survives; the claim that the session was
            // left alone does not. `success` was already false for want of a postcondition, so the
            // message is what carries this, and it has to.
            assert_eq!(result["dispatchSuccess"], json!(true));
            assert_eq!(result["success"], json!(false));
            assert!(
                result["message"]
                    .as_str()
                    .unwrap()
                    .contains("X input focus moved"),
                "{}",
                result["message"]
            );
        }

        #[test]
        fn a_stale_target_aborts_before_delivery_as_an_error_rather_than_a_refusal() {
            // Revalidation failing is not the daemon declining to act: the request was fine and
            // the target is no longer what it was, which a caller has to be able to tell apart
            // from a policy or capability decision.
            let backend = bound_backend(true);
            *backend.pixel_result.borrow_mut() = Err(PixelDispatchError::Stale(
                "the resolved element no longer covers the point this plan aimed at".into(),
            ));
            let _handle = backend.snapshot.handle(0);
            let clicks = backend.clicks.clone();
            let mut router = router_for(backend);

            let response = router
                .request(request("click", json!({"target": {"x": 10.0, "y": 10.0}})))
                .unwrap();

            let JsonRpcResponse::Failure(failure) = response else {
                panic!("a stale target is a transport error, not an action result")
            };
            assert_eq!(failure.error.code, -32003);
            assert!(
                failure.error.message.contains("no longer covers the point"),
                "{}",
                failure.error.message
            );
            // Nothing escalated to the loud rung behind the caller's back.
            assert_eq!(*clicks.borrow(), 0);
        }

        #[test]
        fn the_pixel_candidate_carries_the_toolkits_own_refusal() {
            // Each of these is the message the acceptance table itself produces, so this asserts
            // the whole path from a measured verdict to what a caller is told, rather than a
            // string the test invented.
            let router = Router::new(backend(vec![], None));
            let cases = [
                // Measured and refused: GTK 4 receives neither event.
                (
                    PixelAction::Click,
                    Toolkit {
                        name: "GTK".into(),
                        version: "4.20.3".into(),
                    },
                    "4.20.3",
                ),
                // A version series nobody measured, naming the series that was.
                (
                    PixelAction::Keyboard,
                    Toolkit {
                        name: "Qt".into(),
                        version: "6.12.0".into(),
                    },
                    "6.11.x",
                ),
                // Measured, accepted, and still refused: Qt asks to be activated on a click.
                (
                    PixelAction::Click,
                    Toolkit {
                        name: "Qt".into(),
                        version: "6.11.1".into(),
                    },
                    "requests activation",
                ),
            ];
            for (action, toolkit, expected) in cases {
                let reason = pixel::accepts(action, &toolkit)
                    .expect_err("none of these toolkits accept this action in the background");
                let ladder = router.global_input_ladder(
                    Capability::PointerInput,
                    "XTest pointer",
                    &PixelPlan::unavailable(reason),
                );

                let candidate = &ladder[0];
                assert_eq!(candidate.rung, DeliveryRung::Pixel);
                assert_eq!(
                    candidate.unavailable,
                    Some(DeliveryRefusalReason::BackgroundPixelUnsupported)
                );
                let message = candidate.unavailable_message.clone().unwrap();
                assert!(message.contains(&toolkit.name), "{message}");
                assert!(message.contains(expected), "{message}");
            }
        }

        #[test]
        fn a_point_no_window_of_the_application_owns_refuses_by_name() {
            // The geometry half of the binding. A target whose toolkit was cleared still has no
            // pixel rung when its window is not the one on top at the resolved point, and the
            // caller is told which of the two it was.
            let backend = transactional_backend();
            *backend.click_plan.borrow_mut() = Ok(PixelPlan::unavailable(
                "no top-level window of the Chromium 1.0 application running as process 4242 owns \
                 the point the resolved element sits at; it is either off-screen or covered by \
                 another window there",
            ));
            let _handle = backend.snapshot.handle(0);
            let dispatches = backend.pixel_dispatches.clone();
            let mut router = router_for(backend);

            let response = router
                .request(request("click", json!({"target": {"x": 10.0, "y": 10.0}})))
                .unwrap();

            let result = refusal(&response);
            // The policy boundary outranks it in the reason a caller is given, because opting in
            // is the thing they can act on and it would work. The geometry obstacle it outranks
            // still travels, so the caller learns which of the two halves of the binding failed.
            assert_eq!(result["refusal"]["reason"], json!("foregroundNotPermitted"));
            assert_eq!(result["delivery"], Value::Null);
            assert!(
                result["refusal"]["alsoRefused"][0]["message"]
                    .as_str()
                    .unwrap()
                    .contains("owns the point the resolved element sits at"),
                "{}",
                result["refusal"]["alsoRefused"][0]["message"]
            );
            assert!(dispatches.borrow().is_empty(), "nothing was delivered");
        }

        #[test]
        fn the_toolkits_own_refusal_reaches_the_caller_beside_the_policy_refusal() {
            // The whole path, from the measured acceptance table to what a caller reads. The
            // reported reason is the policy boundary, and the toolkit sentence rides beside it —
            // without which a caller cannot tell a GTK 3 window, which will never take a
            // background click, from one where opting in is all that stands in the way.
            let toolkit = Toolkit {
                name: "gtk".into(),
                version: "3.24.51".into(),
            };
            let measured = pixel::accepts(PixelAction::Click, &toolkit)
                .expect_err("GTK 3 does not accept a background click");
            let backend = transactional_backend();
            *backend.click_plan.borrow_mut() = Ok(PixelPlan::unavailable(measured.clone()));
            let _handle = backend.snapshot.handle(0);
            let clicks = backend.clicks.clone();
            let dispatches = backend.pixel_dispatches.clone();
            let mut router = router_for(backend);

            let response = router
                .request(request("click", json!({"target": {"x": 10.0, "y": 10.0}})))
                .unwrap();

            let result = refusal(&response);
            assert_eq!(result["refusal"]["reason"], json!("foregroundNotPermitted"));
            let obstacle = &result["refusal"]["alsoRefused"][0];
            assert_eq!(obstacle["rung"], json!("pixel"));
            assert_eq!(obstacle["reason"], json!("backgroundPixelUnsupported"));
            // Byte for byte the acceptance table's own sentence, naming the toolkit and version.
            assert_eq!(obstacle["message"], json!(measured));
            assert!(
                obstacle["message"]
                    .as_str()
                    .unwrap()
                    .contains("gtk 3.24.51"),
                "{}",
                obstacle["message"]
            );
            assert_eq!(*clicks.borrow(), 0);
            assert!(dispatches.borrow().is_empty(), "nothing was delivered");
        }

        #[test]
        fn a_planner_that_failed_leaves_the_foreground_rung_reachable() {
            // A bus timeout while planning is not a reason to fail a click that could still have
            // travelled the loud rung, so it becomes an unavailable plan carrying its own cause.
            let backend = transactional_backend();
            *backend.click_plan.borrow_mut() = Err(BackendError::Operation {
                operation: "toolkit name".into(),
                message: "timed out".into(),
                diagnostic: None,
            });
            let _handle = backend.snapshot.handle(0);
            let clicks = backend.clicks.clone();
            let mut router = router_for(backend);

            let response = router
                .request(request(
                    "click",
                    json!({"target": {"x": 10.0, "y": 10.0}, "deliveryPolicy": "foregroundPermitted"}),
                ))
                .unwrap();

            let result = refusal(&response);
            assert_eq!(result["delivery"], json!("foreground"));
            assert_eq!(*clicks.borrow(), 1);
        }

        #[test]
        fn an_aimed_keyboard_request_binds_the_application_it_named() {
            let backend = bound_backend(false);
            let keystrokes = backend.keystrokes.clone();
            let planned = backend.planned.clone();
            let dispatches = backend.pixel_dispatches.clone();
            let mut router = router_for(backend);

            let response = router
                .request(request("keyboard", json!({"app": "App", "text": "axon"})))
                .unwrap();

            let result = refusal(&response);
            assert_eq!(result["delivery"], json!("pixel"));
            assert_eq!(result["dispatchSuccess"], json!(true));
            // Bound by the backend's own identity for the application, not by the display name the
            // request carried — which is the distinction that decides which window is typed into.
            let planned = planned.borrow();
            let request = planned.first().expect("the router planned the pixel rung");
            assert_eq!(request.application, APP_IDENTITY);
            assert!(
                request.handle.is_none() && request.point.is_none(),
                "keyboard input names an application rather than an element"
            );
            assert_eq!(*keystrokes.borrow(), 0, "the pixel rung is not XTest");
            // Keystrokes name an application rather than an element, so the bound target carries
            // a window and no converted point.
            assert!(dispatches.borrow()[0].aim.is_none());
            assert!(result["targetWindow"].get("windowPoint").is_none());
        }

        #[test]
        fn a_keyboard_dispatch_reports_pointer_motion_it_cannot_have_caused_without_failing() {
            // Someone was using their mouse while the keystrokes were delivered. `XSendEvent`
            // keyboard events touch no pointing device, so that motion says nothing about the
            // delivery, and calling it a broken promise would fail an action that worked.
            let backend = bound_backend(false);
            *backend.pixel_result.borrow_mut() = Ok(PixelDispatch {
                complete: true,
                partial: None,
                frontmost_unchanged: true,
                input_focus_unchanged: true,
                pointer_unchanged: false,
            });
            let mut router = router_for(backend);

            let response = router
                .request(request("keyboard", json!({"app": "App", "text": "axon"})))
                .unwrap();

            let result = refusal(&response);
            assert_eq!(result["delivery"], json!("pixel"));
            assert_eq!(result["dispatchSuccess"], json!(true));
            assert_eq!(
                result["message"],
                Value::Null,
                "nothing this dispatch could have done went wrong"
            );
            // The observation is reported rather than hidden; what it is not is a verdict.
            let background = &result["backgroundDelivery"];
            assert_eq!(background["pointerUnchanged"], json!(false));
            assert_eq!(background["pointerAsserted"], json!(false));
        }

        #[test]
        fn a_click_dispatch_that_moved_the_pointer_is_still_not_a_background_delivery() {
            // The same reading, held against a dispatch that sends pointer events. One that
            // reached the shared devices would move the real cursor, and nothing here can tell
            // that from the hand on the mouse, so the rung reports what it could not prove.
            let backend = bound_backend(true);
            *backend.pixel_result.borrow_mut() = Ok(PixelDispatch {
                complete: true,
                partial: None,
                frontmost_unchanged: true,
                input_focus_unchanged: true,
                pointer_unchanged: false,
            });
            let _handle = backend.snapshot.handle(0);
            let mut router = router_for(backend);

            let response = router
                .request(request("click", json!({"target": {"x": 10.0, "y": 10.0}})))
                .unwrap();

            let result = refusal(&response);
            assert_eq!(result["dispatchSuccess"], json!(true));
            assert_eq!(result["success"], json!(false));
            assert!(
                result["message"]
                    .as_str()
                    .unwrap()
                    .contains("the real pointer moved across the dispatch"),
                "{}",
                result["message"]
            );
            assert_eq!(result["backgroundDelivery"]["pointerAsserted"], json!(true));
        }

        #[test]
        fn keyboard_naming_no_application_has_no_target_window_to_bind() {
            // Not a gap being papered over: a request addressed at whatever holds the foreground
            // is a request with no target, and the pixel rung is target-bound by definition.
            let backend = bound_backend(false);
            let planned = backend.planned.clone();
            let keystrokes = backend.keystrokes.clone();
            let mut router = router_for(backend);

            let response = router
                .request(request(
                    "keyboard",
                    json!({"text": "axon", "deliveryPolicy": "foregroundPermitted"}),
                ))
                .unwrap();

            let result = refusal(&response);
            assert_eq!(result["delivery"], json!("foreground"));
            assert_eq!(*keystrokes.borrow(), 1);
            assert!(
                planned.borrow().is_empty(),
                "an unaimed request has no application to plan against"
            );
        }

        #[test]
        fn drag_has_no_pixel_rung_because_nothing_measured_a_held_button() {
            let router = Router::new(backend(vec![], None));
            let ladder = router.global_input_ladder(
                Capability::PointerInput,
                "XTest pointer",
                &PixelPlan::unavailable(NO_DRAG_PIXEL),
            );

            assert_eq!(
                ladder[0].unavailable,
                Some(DeliveryRefusalReason::BackgroundPixelUnsupported)
            );
            let message = ladder[0].unavailable_message.clone().unwrap();
            assert!(message.contains("holds a button down"), "{message}");
        }
    }
}
