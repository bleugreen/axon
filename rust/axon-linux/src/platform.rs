use crate::lifecycle::ACCESSIBILITY_DISABLED;
use crate::{
    BackgroundPixelInput, PixelAim, PixelDispatch, PixelDispatchError, PixelPlan, PixelTarget,
    PointerTargetVerifier, SourceWindow, VisualObservation,
    pixel::{self, PixelAction},
    portal::TokenStore,
    screencast::{CaptureError, INTERACTIVE_TIMEOUT, ScreenCapture, ScreenCastActor},
    x11::{X11Session, coordinate},
};

#[path = "global_input.rs"]
mod global_input;
use atspi::{
    CoordType, ObjectRefOwned, State,
    proxy::{
        accessible::{AccessibleProxy, ObjectRefExt},
        bus::BusProxy,
        proxy_ext::ProxyExt,
    },
    zbus::{
        self,
        fdo::{DBusProxy, PropertiesProxy},
        names::{BusName, InterfaceName},
        proxy::CacheProperties,
    },
};
use axon_core::{
    AppQuery, Application, BackendError, Capability, CapabilityInfo, CaptureBounds,
    ChildPageCapture, ChildPageRequest, GlobalInputObserver, KeyboardIntent, Node, Observation,
    ObserverQuiescence, PlatformBackend, RecordedAppIdentity, RecordedElementEvidence,
    RecordedFocusedEvidence, RecordedInputEvent, RecordedPoint, RecordedSettleEvidence,
    RecordedTargetEvidence, RecordingEvidenceProvider, RecordingScope, Rect, Screenshot, Snapshot,
    SnapshotHandle, Window, reason,
};
use std::{
    collections::{HashMap, HashSet},
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

/// The well-known name of the AT-SPI registry, the one object whose location is known in advance.
/// Every other object is reached from it, addressed by the bus name it reports.
const REGISTRY: &str = "org.a11y.atspi.Registry";

const MAX_DEPTH: usize = 18;
const MAX_NODES: usize = 2_000;
const CALL_TIMEOUT: Duration = Duration::from_secs(2);

/// How long a provider is given to publish a tree it has claimed, and how often that is checked.
///
/// Chromium builds the tree in its renderer and pushes it to the browser process, so the answer is
/// neither immediate nor slow: the 2026-08-08 probe recorded in `docs/cross-platform.md` measured
/// 0.09s for Electron 33 and 1.12s for Chrome 151. The ceiling is generous against a loaded machine
/// and a heavy page. Only an application that is actually withholding waits at all, and only on the
/// first capture of it, so a provider that never publishes cannot tax every later `look`.
pub const ACTIVATION_TIMEOUT: Duration = Duration::from_secs(3);
const ACTIVATION_POLL: Duration = Duration::from_millis(50);

const NODE_LIMIT_REACHED: &str = "node limit reached";

/// Said of a node the walk never asked about, because it sits at [`MAX_DEPTH`]. Reporting it as a
/// childless leaf would be the same lie as reporting a withheld subtree as an empty one.
const DEPTH_LIMIT_REACHED: &str = "depth limit reached";

/// Said of a node whose provider answered with AT-SPI's null reference in place of a child.
///
/// States what was observed and diagnoses nothing. `Null` is AT-SPI's general sentinel for "no
/// object": a provider that has not built a subtree emits it, and so does one with an ordinary
/// hole in its child range — a cell not yet instantiated, a child destroyed mid-enumeration.
/// Those are different situations, but they leave the caller holding fewer children than the
/// provider claimed, and that is true of both and worth saying either way. A window that published
/// a menu bar and withheld everything else must not read as a window that contains only a menu
/// bar. Which answers are worth *waiting* on is a stricter question, and it is answered in
/// [`Actor::withholding`] rather than here.
pub const CHILD_NOT_PUBLISHED: &str = "the provider returned a null reference in place of a child";

const NO_APPLICATION_MATCHED: &str = "no AT-SPI application matched";
const NOTHING_ON_THE_BUS: &str = "no applications are on the accessibility bus";

/// How long the application-to-process map is trusted before it is read again.
///
/// Long enough that one foreground transaction reads it once rather than four times, and short
/// enough that a process id the kernel reused after an application exited cannot be believed for
/// long. A miss also forces a fresh read, so a newly launched application is found immediately.
const IDENTITY_FRESHNESS: Duration = Duration::from_secs(2);

const NO_X_DISPLAY: &str = "no X display is reachable from this session, so there is no synthetic \
     input device to deliver through";
const WAYLAND_SESSION: &str = "this is a Wayland session: the compositor does not permit \
     unrestricted synthetic input, and X11 cannot read or set the Wayland foreground even where \
     XWayland is running alongside";
const WAYLAND_SCREENSHOT: &str = "a desktop portal authorization flow is required";
const NO_WINDOW_MANAGER: &str = "this X11 session has no EWMH-capable window manager, so the \
     foreground application can be neither read nor activated";
const NO_XTEST: &str = "this X server does not provide the XTEST extension, so there is no way to \
     post synthetic input to it";
const NO_RECORD: &str = "this X server does not provide the RECORD extension, so there is no way \
     to observe input this daemon did not send";
const WAYLAND_OBSERVATION: &str = "this is a Wayland session: the compositor delivers input only \
     to the surface it is aimed at, and there is no listen-only global input protocol to ask it \
     for the rest -- by design rather than by omission";

/// How far out from a recorded event this backend looks for something worth naming.
///
/// Much shallower than a capture walk, and deliberately so: this runs once per pointer event, at
/// event time, against providers answering across D-Bus at up to [`CALL_TIMEOUT`] each. Shared core
/// only needs the actionable ancestry near the hit; it re-resolves whatever it is given against a
/// full snapshot afterwards.
const RECORDED_ANCESTRY: usize = 6;

/// How far a descent through the accessibility tree towards a point may go.
///
/// `GetAccessibleAtPoint` answers with a direct child rather than the deepest hit, so reaching a
/// leaf means asking repeatedly. A provider that answers with itself, or with a cycle, would
/// otherwise loop here at event time.
const MAX_POINT_DESCENT: usize = MAX_DEPTH;

type Reply<T> = mpsc::Sender<Result<T, BackendError>>;
enum Command {
    Enumerate(Reply<Vec<Application>>),
    Identities(Reply<Vec<AppIdentity>>),
    Identity(AppQuery, Reply<Option<String>>),
    Capture(AppQuery, CaptureBounds, Reply<Snapshot>),
    CaptureChildPage(SnapshotHandle, ChildPageRequest, Reply<ChildPageCapture>),
    RetainsHandle(SnapshotHandle, Reply<bool>),
    AccessibilityEnabled(Reply<Option<bool>>),
    Invoke(SnapshotHandle, String, Reply<()>),
    Read(SnapshotHandle, Reply<Option<String>>),
    Set(SnapshotHandle, String, Reply<()>),
    Focus(SnapshotHandle, Reply<()>),
    Toolkit(String, Reply<Option<pixel::Toolkit>>),
    /// Recording evidence: what the interface looked like at one screen point.
    ///
    /// Answered on this actor rather than on an accessibility-bus connection of the observer's
    /// own, because one native worker per process is the discipline this crate is built on. The
    /// observer holds a clone of this channel and asks at event time, which is the only time the
    /// answer is true.
    ///
    /// The process comes with the point because AT-SPI cannot supply it: the bus exposes no
    /// stacking order, so choosing between two applications whose windows both cover a point would
    /// be a guess here. X11 answers it as a fact, and the observer asks X11 first.
    PointEvidence(u32, (f64, f64), Reply<Option<RecordedTargetEvidence>>),
    /// Recording evidence: the focused element and the complete value `setValue` authoring needs.
    FocusedEvidence(u32, Reply<Option<RecordedFocusedEvidence>>),
    /// Recording evidence: the application a process owns, named as `enumerate` names it.
    RecordedIdentity(u32, Reply<Option<RecordedAppIdentity>>),
    /// The deepest element at a screen point, for `hitTest`.
    Hit(u32, (f64, f64), Reply<Option<Node>>),
    Extents(SnapshotHandle, Reply<Option<Rect>>),
}

#[derive(Clone)]
pub(crate) struct ScreenCaptureProvider {
    actor: Arc<Mutex<ScreenCastActor>>,
    factory: Arc<dyn Fn() -> ScreenCastActor + Send + Sync>,
    request_lock: Arc<Mutex<()>>,
}

impl ScreenCaptureProvider {
    fn production(store: TokenStore) -> Self {
        let factory: Arc<dyn Fn() -> ScreenCastActor + Send + Sync> =
            Arc::new(move || ScreenCastActor::spawn_production(store.clone()));
        Self {
            actor: Arc::new(Mutex::new(factory())),
            factory,
            request_lock: Arc::new(Mutex::new(())),
        }
    }

    #[cfg(test)]
    fn with_factory(factory: Arc<dyn Fn() -> ScreenCastActor + Send + Sync>) -> Self {
        Self {
            actor: Arc::new(Mutex::new(factory())),
            factory,
            request_lock: Arc::new(Mutex::new(())),
        }
    }

    pub(crate) fn capture(&self, reauthorize: bool) -> Result<ScreenCapture, CaptureError> {
        let _request = self
            .request_lock
            .lock()
            .expect("screen capture provider request lock poisoned");
        let actor = if reauthorize {
            let replacement = (self.factory)();
            let previous = std::mem::replace(
                &mut *self.actor.lock().expect("screen capture provider poisoned"),
                replacement.clone(),
            );
            drop(previous);
            replacement
        } else {
            self.actor
                .lock()
                .expect("screen capture provider poisoned")
                .clone()
        };
        actor.capture(reauthorize, INTERACTIVE_TIMEOUT)
    }
}

/// Selects the requested direct-child range before any of those children are traversed.
fn child_page<T>(children: Vec<T>, offset: usize, limit: Option<usize>) -> (Vec<T>, usize, usize) {
    let offset = offset.min(children.len());
    let available = children.len() - offset;
    let limit = limit.unwrap_or(available).min(available);
    (
        children.into_iter().skip(offset).take(limit).collect(),
        offset,
        limit,
    )
}

/// The operation name a handle that can no longer be resolved fails under.
///
/// Named once because two callers depend on telling it apart from every other failure: a retained
/// reference that has gone is a stale target, which must abort a dispatch before anything is sent,
/// while a bus that timed out is an operational failure that says nothing about the target.
pub(crate) const RESOLVE_HANDLE: &str = "resolve handle";

/// Why an application with no declared toolkit gets no target-bound rung.
const NO_TOOLKIT_SIGNATURE: &str = "the target application publishes no AT-SPI application object \
     to declare a toolkit, so there is no measured signature to decide whether it acts on \
     window-targeted delivery";

/// How long the background invariants are given to catch a toolkit that reacts by activating
/// itself or moving the pointer.
///
/// This backend has no completion boundary to read them across, and that is a real difference from
/// the Windows rung rather than an oversight. `XSendEvent` hands the events to the X server, and a
/// round trip proves the *server* processed the request; when the target's own main loop dequeues
/// them is not observable from here. So the readings after a dispatch are taken after a bounded
/// pause instead, long enough for an idle toolkit to dequeue and handle an event and short enough
/// that no dispatch waits on it noticeably.
///
/// It is a backstop and not the defence. The defence is the acceptance table: a toolkit measured
/// to act on these events while requesting activation is refused outright rather than delivered to
/// and watched, which is exactly why Qt's click is absent from it.
const PIXEL_SETTLE: Duration = Duration::from_millis(150);

/// An AT-SPI application paired with the process that owns it.
///
/// The process id is the bridge between this backend's two halves: AT-SPI knows applications by bus
/// name, EWMH knows windows by `_NET_WM_PID`, and the process is the only fact both agree on.
#[derive(Clone, Debug)]
struct AppIdentity {
    identity: String,
    process_id: u32,
}

/// Whether this session has a path to global input, and if not, the reason a caller is owed.
enum InputSession {
    /// A live X11 connection to an EWMH-capable window manager: the foreground rung exists here.
    Available(Box<X11Session>),
    Unavailable(&'static str),
}

/// Screenshot capture is independent of input delivery. Wayland owns a lazy portal actor while X11
/// keeps the existing window-targeted capture path.
enum ScreenshotProvider {
    X11(Box<X11Session>),
    Unavailable(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScreenshotProviderKind {
    X11,
    Unavailable(&'static str),
}

/// What this session can be observed to provide. Every one of these is required, and each is
/// missing for its own reason, so a caller is told which.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SessionFacts {
    wayland: bool,
    x_display: bool,
    window_manager: bool,
    screenshot_windows: bool,
    xtest: bool,
    record: bool,
}

/// Why global input cannot be delivered in this session, or `None` when it can.
///
/// Pure, and separated from the probing above it, so the decision is tested on every host rather
/// than only where each of these conditions can be arranged — an X server without XTEST especially,
/// which no ordinary desktop and no CI lane will produce by accident.
///
/// Wayland outranks the rest, and is not redundant with them. Mutter under Wayland runs XWayland,
/// publishes EWMH for X11 clients, and injects XTest globally, so every other fact here can be true
/// while a Wayland-native application holds a focus X11 can neither see nor give back. A mechanism
/// that works while its proof quietly does not is the precise failure this contract exists to
/// refuse.
fn input_restriction(facts: SessionFacts) -> Option<&'static str> {
    if facts.wayland {
        return Some(WAYLAND_SESSION);
    }

    if !facts.x_display {
        return Some(NO_X_DISPLAY);
    }
    if !facts.window_manager {
        return Some(NO_WINDOW_MANAGER);
    }
    if !facts.xtest {
        return Some(NO_XTEST);
    }
    None
}

/// Why this session cannot observe global input, or `None` when it can.
///
/// Pure, and separated from the probing, for the same reason [`input_restriction`] is: a server
/// without RECORD is something no ordinary desktop and no CI lane produces by accident, and the
/// decision has to be tested somewhere it can be arranged.
///
/// Wayland outranks everything, and it is not redundant with the rest. Mutter under Wayland runs
/// XWayland, which answers as a complete X server and does provide RECORD -- and records only what
/// reaches XWayland's own clients. A Wayland-native application's input never appears there at all,
/// so an observer that trusted the extension check would record a session that looks empty while
/// the user works.
///
/// A window manager is deliberately *not* required. Without one a recording still captures
/// keystrokes and clicks; what it loses is the ability to name the application under a point, which
/// costs the click its semantic target and not the recording its existence.
fn observation_restriction(facts: SessionFacts) -> Option<(&'static str, &'static str)> {
    if facts.wayland {
        return Some((reason::WAYLAND_RESTRICTED, WAYLAND_OBSERVATION));
    }
    if !facts.x_display {
        return Some((reason::NO_X_DISPLAY, NO_X_DISPLAY));
    }
    if !facts.record {
        return Some((reason::NO_RECORD_EXTENSION, NO_RECORD));
    }
    None
}

/// Why a screen point cannot be resolved to an element, or `None` when it can.
///
/// Not the same question as synthetic input, and the difference is XTEST: naming what is under a
/// point reads the window tree and needs nothing to post with. A session that can see but not type
/// is a real session, and reusing [`input_restriction`] here would refuse a hit test on it for a
/// reason that is about something else.
///
/// No window manager is required either. The process is read from the client's own `_NET_WM_PID`,
/// which an application sets on itself, rather than from the manager's `_NET_CLIENT_LIST`.
fn point_lookup_restriction(facts: SessionFacts) -> Option<(&'static str, &'static str)> {
    if facts.wayland {
        return Some((reason::WAYLAND_RESTRICTED, WAYLAND_SESSION));
    }
    if !facts.x_display {
        return Some((reason::NO_X_DISPLAY, NO_X_DISPLAY));
    }
    None
}

/// Why an application window cannot be located and captured in this session.
fn screenshot_provider_kind(facts: SessionFacts) -> ScreenshotProviderKind {
    if facts.wayland {
        ScreenshotProviderKind::Unavailable(WAYLAND_SCREENSHOT)
    } else if !facts.x_display {
        ScreenshotProviderKind::Unavailable(NO_X_DISPLAY)
    } else if !facts.screenshot_windows {
        ScreenshotProviderKind::Unavailable(NO_WINDOW_MANAGER)
    } else {
        ScreenshotProviderKind::X11
    }
}

/// Observes the desktop once. Both provider selections consume this same immutable snapshot.
fn session_facts() -> SessionFacts {
    let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
    let x11 = (!wayland).then(X11Session::connect).flatten();
    SessionFacts {
        wayland,
        x_display: x11.is_some(),
        window_manager: x11.as_ref().is_some_and(X11Session::supports_ewmh),
        screenshot_windows: x11
            .as_ref()
            .is_some_and(X11Session::supports_screenshot_capture),
        xtest: x11.as_ref().is_some_and(X11Session::supports_xtest),
        record: x11.as_ref().is_some_and(X11Session::supports_record),
    }
}

fn input_session(facts: SessionFacts) -> InputSession {
    match input_restriction(facts) {
        None => X11Session::connect()
            .map(Box::new)
            .map(InputSession::Available)
            .unwrap_or(InputSession::Unavailable(NO_X_DISPLAY)),
        Some(reason) => InputSession::Unavailable(reason),
    }
}

fn screenshot_error(reason: &'static str) -> BackendError {
    if reason == WAYLAND_SCREENSHOT {
        BackendError::CapabilityReason {
            capability: Capability::Screenshot,
            code: crate::portal::AUTHORIZATION_REQUIRED,
            reason: reason.into(),
            diagnostic: None,
        }
    } else {
        capability(Capability::Screenshot, reason)
    }
}

fn screenshot_provider(facts: SessionFacts) -> ScreenshotProvider {
    match screenshot_provider_kind(facts) {
        ScreenshotProviderKind::Unavailable(WAYLAND_SCREENSHOT) => {
            ScreenshotProvider::Unavailable(WAYLAND_SCREENSHOT)
        }
        ScreenshotProviderKind::X11 => X11Session::connect()
            .map(Box::new)
            .map(ScreenshotProvider::X11)
            .unwrap_or(ScreenshotProvider::Unavailable(NO_X_DISPLAY)),
        ScreenshotProviderKind::Unavailable(reason) => ScreenshotProvider::Unavailable(reason),
    }
}

pub struct LinuxBackend {
    /// The recording seam. Held for the process's lifetime rather than built per session, because
    /// it owns a clone of the AT-SPI actor's command channel and that channel is what lets it read
    /// evidence at event time without opening a second accessibility-bus connection.
    ///
    /// Declared before `tx`, and that ordering is the whole reason it is an `Option`: fields drop
    /// in declaration order, so this releases its threads and its clone of the channel while the
    /// actor is still there to answer, rather than after the channel has closed underneath it.
    global_input: Option<global_input::LinuxGlobalInputObserver>,
    tx: mpsc::Sender<Command>,
    input: InputSession,
    screenshot: ScreenshotProvider,
    screen_capture: Option<ScreenCaptureProvider>,
    /// A connection kept for asking the X server about the session rather than acting on it: what
    /// process owns what is under a point.
    ///
    /// Its own connection because its availability is its own question. A session can answer that
    /// and still refuse synthetic input, so borrowing the delivery provider's connection would
    /// refuse a hit test for a reason that has nothing to do with hit testing.
    lookup: Option<Box<X11Session>>,
    /// Why this session cannot observe global input, or `None` when it can. Decided once from the
    /// same facts every other provider is chosen from, so the capability census, the preflight,
    /// and a `recording.start` that reached the observer cannot disagree.
    observation: Option<(&'static str, &'static str)>,
    /// Why a screen point cannot be resolved to an element, or `None` when it can.
    point_lookup: Option<(&'static str, &'static str)>,
    /// AT-SPI identity to process id, read on demand and refreshed when stale or missed.
    identities: Vec<AppIdentity>,
    identities_read: Option<Instant>,
}

/// The typed refusal a caller is owed when this session cannot observe global input.
///
/// A `CapabilityReason` rather than a bare `Capability`, so the specific reason survives to the
/// wire as `data.code`: a caller that only learned "unavailable" could not tell a Wayland session,
/// where the answer is permanent, from an X server started without RECORD, where it is an option.
fn observation_refusal(code: &'static str, reason: &'static str) -> BackendError {
    BackendError::CapabilityReason {
        capability: Capability::ObserveGlobalInput,
        code,
        reason: reason.into(),
        diagnostic: None,
    }
}

fn point_lookup_refusal(code: &'static str, reason: &'static str) -> BackendError {
    BackendError::CapabilityReason {
        capability: Capability::HitTest,
        code,
        reason: reason.into(),
        diagnostic: None,
    }
}

impl LinuxBackend {
    pub fn start() -> Result<Self, BackendError> {
        let (tx, rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("axon-atspi".into())
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build();
                match runtime {
                    Ok(rt) => rt.block_on(async move {
                        match Actor::connect().await {
                            Ok(mut actor) => {
                                let _ = ready_tx.send(Ok(()));
                                actor.run(rx).await;
                            }
                            Err(e) => {
                                let _ = ready_tx.send(Err(e));
                            }
                        }
                    }),
                    Err(e) => {
                        let _ = ready_tx.send(Err(operation("runtime", e)));
                    }
                }
            })
            .map_err(|e| operation("start AT-SPI actor", e))?;
        ready_rx
            .recv()
            .map_err(|_| operation("start AT-SPI actor", "actor exited"))??;
        // Missing desktop mechanisms are ordinary states: semantic capture runs on AT-SPI alone.
        // Probe once so input and screenshot provider selection cannot disagree about the session.
        let facts = session_facts();
        let point_lookup = point_lookup_restriction(facts);
        Ok(Self {
            global_input: Some(global_input::LinuxGlobalInputObserver::new(tx.clone())),
            lookup: point_lookup
                .is_none()
                .then(X11Session::connect)
                .flatten()
                .map(Box::new),
            observation: observation_restriction(facts),
            point_lookup,
            tx,
            input: input_session(facts),
            screenshot: screenshot_provider(facts),
            screen_capture: facts
                .wayland
                .then(|| TokenStore::from_environment().ok())
                .flatten()
                .map(ScreenCaptureProvider::production),
            identities: Vec::new(),
            identities_read: None,
        })
    }

    fn ask<T>(&self, make: impl FnOnce(Reply<T>) -> Command) -> Result<T, BackendError> {
        let (tx, rx) = mpsc::channel();
        self.tx
            .send(make(tx))
            .map_err(|_| operation("AT-SPI request", "actor exited"))?;
        rx.recv()
            .map_err(|_| operation("AT-SPI request", "actor exited"))?
    }

    /// The X11 session, or the reason this one cannot deliver global input.
    fn x11(&self, capability_needed: Capability) -> Result<&X11Session, BackendError> {
        match &self.input {
            InputSession::Available(session) => Ok(session.as_ref()),
            InputSession::Unavailable(reason) => Err(capability(capability_needed, reason)),
        }
    }

    pub(crate) fn screenshot_capability(&self) -> CapabilityInfo {
        let (usable, restriction) = match &self.screenshot {
            ScreenshotProvider::X11(_) => (true, None),
            ScreenshotProvider::Unavailable(reason) => (false, Some((*reason).to_string())),
        };
        CapabilityInfo {
            capability: Capability::Screenshot,
            usable,
            restriction,
        }
    }

    pub(crate) fn screen_capture_handle(&self) -> Option<ScreenCaptureProvider> {
        self.screen_capture.clone()
    }

    /// Whether this session has accessibility switched on, or `None` when the bus will not say.
    ///
    /// Read on demand rather than remembered. An assistive technology can switch it on at any
    /// moment, and while that does not reach an application already running, every application
    /// started afterwards joins the bus — so a remembered answer would describe a session that no
    /// longer exists. This is what the health document reports as the session's
    /// `accessibilityEnabled`.
    pub fn accessibility_enabled(&self) -> Option<bool> {
        self.ask(Command::AccessibilityEnabled).ok().flatten()
    }

    fn input_restriction(&self) -> Option<&'static str> {
        match &self.input {
            InputSession::Available(_) => None,
            InputSession::Unavailable(reason) => Some(reason),
        }
    }

    fn observer(&mut self) -> &mut global_input::LinuxGlobalInputObserver {
        self.global_input
            .as_mut()
            .expect("the global input observer lives as long as the backend")
    }

    /// Which process owns whatever is under a screen point, or the reason this session cannot say.
    pub(crate) fn process_at(&self, point: (f64, f64)) -> Result<Option<u32>, BackendError> {
        if let Some((code, reason)) = self.point_lookup {
            return Err(point_lookup_refusal(code, reason));
        }
        let session = self
            .lookup
            .as_ref()
            .ok_or_else(|| point_lookup_refusal(reason::NO_X_DISPLAY, NO_X_DISPLAY))?;
        session.process_at((coordinate(point.0), coordinate(point.1)))
    }

    fn read_identities(&mut self) -> Result<(), BackendError> {
        self.identities = self.ask(Command::Identities)?;
        self.identities_read = Some(Instant::now());
        Ok(())
    }

    /// Searches the application-to-process map, reading it again if it is stale or if the first
    /// look misses. A miss against a cached map may only mean the map is older than the
    /// application, and concluding "no such application" from that would be wrong.
    fn lookup<T>(
        &mut self,
        find: impl Fn(&AppIdentity) -> Option<T>,
    ) -> Result<Option<T>, BackendError> {
        let stale = self
            .identities_read
            .is_none_or(|read| read.elapsed() >= IDENTITY_FRESHNESS);
        if stale {
            self.read_identities()?;
        }
        if let Some(found) = self.identities.iter().find_map(&find) {
            return Ok(Some(found));
        }
        if stale {
            return Ok(None);
        }
        self.read_identities()?;
        Ok(self.identities.iter().find_map(&find))
    }
}

impl PlatformBackend for LinuxBackend {
    fn capabilities(&self) -> Result<Vec<CapabilityInfo>, BackendError> {
        let usable = [
            Capability::Enumerate,
            Capability::Capture,
            Capability::RetainedHandles,
            Capability::Invoke,
            Capability::ReadValue,
            Capability::SetValue,
            Capability::Focus,
            Capability::SerializeHistory,
        ];
        let unavailable = [(
            Capability::ObserveChanges,
            "AT-SPI event observation is not implemented",
        )];
        // Scroll is refused for a reason about this backend rather than about the session, so it
        // sits apart from both groups: nothing a machine could be reconfigured to do would make it
        // available.
        let scroll = CapabilityInfo {
            capability: Capability::Scroll,
            usable: false,
            restriction: Some("AT-SPI has no portable delta-scroll operation".into()),
        };
        // These two are facts about the running session, like synthetic input below, and each is
        // asked separately because they are separate questions: observing input needs RECORD,
        // naming what is under a point needs a display, and neither needs the other.
        let session_dependent = [
            (Capability::ObserveGlobalInput, self.observation),
            (Capability::HitTest, self.point_lookup),
        ]
        .map(|(capability, restriction)| CapabilityInfo {
            capability,
            usable: restriction.is_none(),
            restriction: restriction.map(|(_, reason)| reason.to_string()),
        });
        // Synthetic input is the one pair whose availability is a fact about the running session
        // rather than about this build, and the same answer decides both the health document and
        // the dispatch ladder.
        let restriction = self.input_restriction();
        let input = [Capability::PointerInput, Capability::KeyboardInput].map(|capability| {
            CapabilityInfo {
                capability,
                usable: restriction.is_none(),
                restriction: restriction.map(str::to_string),
            }
        });
        let screenshot = self.screenshot_capability();
        Ok(usable
            .into_iter()
            .map(|capability| CapabilityInfo {
                capability,
                usable: true,
                restriction: None,
            })
            .chain(
                unavailable
                    .into_iter()
                    .map(|(capability, reason)| CapabilityInfo {
                        capability,
                        usable: false,
                        restriction: Some(reason.into()),
                    }),
            )
            .chain(input)
            .chain(session_dependent)
            .chain([scroll, screenshot])
            .collect())
    }
    fn enumerate_applications(&self) -> Result<Vec<Application>, BackendError> {
        self.ask(Command::Enumerate)
    }
    fn capture(&mut self, app: &AppQuery) -> Result<Snapshot, BackendError> {
        self.capture_bounded(app, CaptureBounds::default())
    }
    fn capture_bounded(
        &mut self,
        app: &AppQuery,
        bounds: CaptureBounds,
    ) -> Result<Snapshot, BackendError> {
        self.ask(|r| Command::Capture(app.clone(), bounds, r))
    }
    fn retains_handle(&mut self, handle: &SnapshotHandle) -> Result<bool, BackendError> {
        self.ask(|r| Command::RetainsHandle(handle.clone(), r))
    }
    fn capture_child_page(
        &mut self,
        target: &SnapshotHandle,
        request: ChildPageRequest,
    ) -> Result<ChildPageCapture, BackendError> {
        self.ask(|r| Command::CaptureChildPage(target.clone(), request, r))
    }
    fn invoke(
        &mut self,
        target: &SnapshotHandle,
        action: &str,
    ) -> Result<axon_core::InvokeEffect, BackendError> {
        self.ask(|r| Command::Invoke(target.clone(), action.into(), r))
            .map(|()| axon_core::InvokeEffect::Performed)
    }
    fn read_value(&self, target: &SnapshotHandle) -> Result<Option<String>, BackendError> {
        self.ask(|r| Command::Read(target.clone(), r))
    }
    fn set_value(&mut self, target: &SnapshotHandle, value: &str) -> Result<(), BackendError> {
        self.ask(|r| Command::Set(target.clone(), value.into(), r))
    }
    fn focus(&mut self, target: &SnapshotHandle) -> Result<(), BackendError> {
        self.ask(|r| Command::Focus(target.clone(), r))
    }
    fn scroll(&mut self, _: &SnapshotHandle, _: (f64, f64)) -> Result<(), BackendError> {
        Err(capability(
            Capability::Scroll,
            "AT-SPI has no portable delta-scroll operation",
        ))
    }
    fn observe(&mut self, _: &AppQuery, _: Duration) -> Result<Observation, BackendError> {
        Err(capability(Capability::ObserveChanges, "not implemented"))
    }
    fn wait_for_value(
        &mut self,
        _: &SnapshotHandle,
        _: &serde_json::Value,
        _: Duration,
    ) -> Result<Observation, BackendError> {
        Err(capability(
            Capability::ObserveChanges,
            "wait_for_value is not implemented",
        ))
    }
    fn pointer_click(&mut self, point: (f64, f64)) -> Result<(), BackendError> {
        self.x11(Capability::PointerInput)?.click(point)
    }
    fn pointer_drag(
        &mut self,
        _: (f64, f64),
        _: (f64, f64),
        _: Duration,
    ) -> Result<(), BackendError> {
        // A drag holds a button down across the whole gesture, so an interrupted one leaves the
        // session in a state no restoration here can describe. It needs its own capability and its
        // own story about a press held across a failure, and has neither yet.
        Err(capability(
            Capability::PointerInput,
            "pointer drag is not implemented on this backend",
        ))
    }
    /// The application is not named here: the transaction has already brought it forward and proved
    /// it, and XTest posts to whatever holds the focus regardless of what this call was told.
    fn keyboard(&mut self, _: &AppQuery, intent: KeyboardIntent<'_>) -> Result<(), BackendError> {
        self.x11(Capability::KeyboardInput)?.keyboard(intent)
    }
    fn screenshot(&mut self, app: &AppQuery) -> Result<Screenshot, BackendError> {
        if let ScreenshotProvider::Unavailable(reason) = &self.screenshot {
            return Err(capability(Capability::Screenshot, reason));
        }

        // X11 capture remains application-targeted and unchanged.
        let identity = self
            .ask(|r| Command::Identity(app.clone(), r))?
            .ok_or_else(|| operation("capture screenshot", "no AT-SPI application matched"))?;
        let process_id = self
            .lookup(|candidate| (candidate.identity == identity).then_some(candidate.process_id))?
            .ok_or_else(|| {
                operation(
                    "capture screenshot",
                    "the matched application has no process id",
                )
            })?;
        match &self.screenshot {
            ScreenshotProvider::X11(session) => session
                .screenshot_for_pid(process_id)
                .map(|(image, _)| image),
            ScreenshotProvider::Unavailable(_) => unreachable!(),
        }
    }
    fn global_input_observer(&mut self) -> Result<&mut dyn GlobalInputObserver, BackendError> {
        match self.observation {
            Some((code, reason)) => Err(observation_refusal(code, reason)),
            None => Ok(self),
        }
    }
    fn hit_test(&mut self, point: (f64, f64)) -> Result<Option<Node>, BackendError> {
        let Some(pid) = self.process_at(point)? else {
            return Ok(None);
        };
        self.ask(|r| Command::Hit(pid, point, r))
    }
    fn supports_foreground_transaction(&self) -> bool {
        matches!(self.input, InputSession::Available(_))
    }

    fn frontmost_application(&mut self) -> Result<Option<String>, BackendError> {
        let Some(process_id) = self.x11(Capability::Focus)?.active_window_pid()? else {
            return Ok(None);
        };
        match self.lookup(|app| (app.process_id == process_id).then(|| app.identity.clone()))? {
            Some(identity) => Ok(Some(identity)),
            // A window whose process has no AT-SPI application is a real foreground this backend
            // cannot name, and so cannot promise to give back. Answering `None` would tell the
            // transaction there was nothing to restore and leave the user's session where Axon
            // put it.
            None => Err(operation(
                "read the foreground application",
                format!(
                    "the foreground window belongs to process {process_id}, which exposes no \
                     AT-SPI application to name or restore"
                ),
            )),
        }
    }

    fn resolve_application(&mut self, app: &AppQuery) -> Result<Option<String>, BackendError> {
        self.ask(|r| Command::Identity(app.clone(), r))
    }

    fn activate_application(&mut self, identity: &str) -> Result<bool, BackendError> {
        let found = self.lookup(|app| (app.identity == identity).then_some(app.process_id))?;
        let Some(process_id) = found else {
            return Ok(false);
        };
        self.x11(Capability::Focus)?.activate_pid(process_id)
    }

    fn pointer_location(&mut self) -> Result<Option<(f64, f64)>, BackendError> {
        self.x11(Capability::PointerInput)?
            .pointer_location()
            .map(Some)
    }

    fn move_pointer(&mut self, to: (f64, f64)) -> Result<bool, BackendError> {
        self.x11(Capability::PointerInput)?.warp_pointer(to)?;
        Ok(true)
    }
}
impl GlobalInputObserver for LinuxBackend {
    fn start(&mut self, scope: &RecordingScope) -> Result<(), BackendError> {
        // Refused here as well as at the route's preflight, because shared core's
        // `UserActionRecorder::start_with_redaction` calls this method directly and a session that
        // cannot observe must not get as far as opening a recording it would have to abandon.
        if let Some((code, reason)) = self.observation {
            return Err(observation_refusal(code, reason));
        }
        // Read here, on the backend, because it already holds a connection to the display. The
        // observer would otherwise open one of its own beside the two RECORD needs.
        let keyboard = self
            .lookup
            .as_ref()
            .ok_or_else(|| observation_refusal(reason::NO_X_DISPLAY, NO_X_DISPLAY))?
            .keyboard_layout()?;
        self.observer().start(scope, keyboard)
    }

    fn poll(&mut self, timeout: Duration) -> Result<Vec<RecordedInputEvent>, BackendError> {
        self.observer().poll(timeout)
    }

    fn stop(&mut self) -> Result<(), BackendError> {
        self.observer().stop()
    }

    fn is_recording(&self) -> bool {
        self.global_input
            .as_ref()
            .is_some_and(global_input::LinuxGlobalInputObserver::is_recording)
    }
}

impl ObserverQuiescence for LinuxBackend {
    fn quiesce_global_input(&mut self) {
        self.observer().quiesce();
    }
}

/// How a recorded application is asked for again, when core needs a fresh capture of it.
///
/// The process id leads because it is the only identity that cannot go ambiguous mid-session, and
/// `select` matches on it alone when it is present. The name follows for the case where no pid was
/// read, and matches applications the way `look` matches them.
fn recorded_app_query(app: &RecordedAppIdentity) -> AppQuery {
    AppQuery {
        process_id: app.process_id,
        name: (!app.name.is_empty()).then(|| app.name.clone()),
        identifier: None,
    }
}

impl RecordingEvidenceProvider for LinuxBackend {
    fn read_focused(&mut self) -> Result<Option<RecordedFocusedEvidence>, BackendError> {
        let Some(pid) = self
            .lookup
            .as_ref()
            .and_then(|session| session.active_window_pid().ok().flatten())
        else {
            return Ok(None);
        };
        self.ask(|r| Command::FocusedEvidence(pid, r))
    }

    fn capture_snapshot(
        &mut self,
        app: &RecordedAppIdentity,
    ) -> Result<Option<Snapshot>, BackendError> {
        // A capture that fails is not a recording that fails. By the time shared core resolves a
        // click, the window it landed in may be gone -- a menu that closed, a dialog that was
        // dismissed -- and `None` is the seam that says so: the action is kept and authored
        // against its point rather than taking the whole session down with it.
        Ok(PlatformBackend::capture(self, &recorded_app_query(app)).ok())
    }

    fn settle(&mut self, _: usize, _: &str) -> Result<RecordedSettleEvidence, BackendError> {
        // A no-op, exactly as it is on macOS and Windows. Shared core calls this to preserve
        // ordering around an appended group; inventing a per-platform settle observation is a
        // separate decision from making a platform record at all, and this issue does not take it.
        Ok(RecordedSettleEvidence::default())
    }
}

impl PointerTargetVerifier for LinuxBackend {
    /// Whether the resolved element still reports a rectangle covering the point the caller is
    /// about to be clicked at.
    ///
    /// This is a freshness check and not a hit test, and the difference is worth stating: it
    /// catches an element that moved, resized, or went away between resolution and dispatch, and
    /// it says nothing about whether another window is sitting on top of it. AT-SPI has no
    /// portable point-to-element lookup to ask that with. The pixel rung answers the occlusion
    /// question separately, by requiring the target's own window to be the one the X server puts
    /// on top at that point.
    fn verify_pointer_target(
        &mut self,
        handle: &SnapshotHandle,
        point: (f64, f64),
    ) -> Result<bool, BackendError> {
        Ok(self
            .element_extents(handle)?
            .is_some_and(|extents| covers(extents, point)))
    }

    fn window_rect(&mut self, window: u32) -> Result<Option<Rect>, BackendError> {
        Ok(self.x11(Capability::PointerInput)?.window_rect(window))
    }
}

/// Whether a rectangle covers a point. The convention lives on `Rect` so every backend and every
/// guard answers this the same way.
fn covers(rect: Rect, point: (f64, f64)) -> bool {
    rect.contains(point)
}

/// What the session looked like at one instant: the three facts a background delivery must leave
/// exactly as it found them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SessionState {
    pointer: (i32, i32),
    input_focus: u32,
    frontmost: Option<u32>,
}

impl LinuxBackend {
    fn toolkit_of(&self, application: &str) -> Result<Option<pixel::Toolkit>, BackendError> {
        self.ask(|r| Command::Toolkit(application.to_string(), r))
    }

    fn element_extents(&self, handle: &SnapshotHandle) -> Result<Option<Rect>, BackendError> {
        self.ask(|r| Command::Extents(handle.clone(), r))
    }

    fn process_of(&mut self, application: &str) -> Result<Option<u32>, BackendError> {
        self.lookup(|app| (app.identity == application).then_some(app.process_id))
    }

    /// Binds one application to the single window a target-bound delivery may go to, or names the
    /// obstacle that stops it.
    ///
    /// `at` is the screen point the action has to land on, when it has one. With a point, the
    /// window is the process's own managed top-level that the X server puts on top there — which
    /// establishes ownership and occlusion in the same question. Without one, the binding is
    /// unambiguous only while the process has exactly one managed top-level window: keystrokes
    /// name no element, so a second window is a second plausible destination and nothing here can
    /// choose between them on the caller's behalf.
    ///
    /// Every refusal is returned as an `Unavailable` plan rather than an error, because each is a
    /// fact about this target that leaves a louder rung free to carry the action.
    fn bind_window(
        &mut self,
        application: &str,
        action: PixelAction,
        at: Option<(i16, i16)>,
    ) -> Result<PixelPlan, BackendError> {
        let Some(toolkit) = self.toolkit_of(application)? else {
            return Ok(PixelPlan::unavailable(NO_TOOLKIT_SIGNATURE));
        };
        let acceptance = match pixel::accepts(action, &toolkit) {
            Ok(acceptance) => acceptance,
            Err(reason) => return Ok(PixelPlan::unavailable(reason)),
        };
        let Some(process_id) = self.process_of(application)? else {
            return Ok(PixelPlan::unavailable(format!(
                "the {toolkit} application on the accessibility bus could not be tied to a running \
                 process, so none of its windows can be identified"
            )));
        };
        let session = match &self.input {
            InputSession::Available(session) => session.as_ref(),
            InputSession::Unavailable(reason) => return Ok(PixelPlan::unavailable(*reason)),
        };
        let window = match at {
            Some(point) => match session.managed_window_at(process_id, point)? {
                Some(window) => window,
                None => {
                    return Ok(PixelPlan::unavailable(format!(
                        "no top-level window of the {toolkit} application running as process \
                         {process_id} owns the point the resolved element sits at; it is either \
                         off-screen or covered by another window there"
                    )));
                }
            },
            None => match session.windows_for_pid(process_id)?.as_slice() {
                [window] => *window,
                [] => {
                    return Ok(PixelPlan::unavailable(format!(
                        "the {toolkit} application running as process {process_id} has no managed \
                         top-level window to deliver to"
                    )));
                }
                many => {
                    return Ok(PixelPlan::unavailable(format!(
                        "the {toolkit} application running as process {process_id} has {} \
                         top-level windows, and keyboard input names no element to choose between \
                         them",
                        many.len()
                    )));
                }
            },
        };
        let geometry = session.window_geometry(window)?;
        Ok(PixelPlan::Bound(Box::new(PixelTarget {
            application: application.to_string(),
            process_identifier: process_id,
            window,
            window_origin: (geometry.origin.0.into(), geometry.origin.1.into()),
            window_size: (geometry.size.0.into(), geometry.size.1.into()),
            toolkit,
            variant: acceptance.variant,
            measured_by: acceptance.evidence,
            aim: None,
        })))
    }

    /// Re-checks everything the plan asserted, immediately before anything is sent.
    ///
    /// The transform comparison is the one that earns its place. A window that moved between
    /// planning and dispatch still exists, still belongs to the same application, and still
    /// carries the same id — and delivering the planned window coordinates into it would land
    /// somewhere the caller never asked for.
    fn revalidate(&mut self, target: &PixelTarget) -> Result<(), PixelDispatchError> {
        let running = self
            .process_of(&target.application)
            .map_err(PixelDispatchError::Backend)?;
        if running != Some(target.process_identifier) {
            // A restarted application owns a different AT-SPI bus name, so this catches the
            // process behind an identity changing under the plan rather than merely exiting.
            return Err(stale(format!(
                "the application this plan was bound to no longer runs as process {}",
                target.process_identifier
            )));
        }
        let session = match &self.input {
            InputSession::Available(session) => session.as_ref(),
            InputSession::Unavailable(reason) => return Err(stale((*reason).to_string())),
        };
        match &target.aim {
            Some(aim) => {
                let point = (
                    coordinate(aim.screen_point.0),
                    coordinate(aim.screen_point.1),
                );
                let owner = session
                    .managed_window_at(target.process_identifier, point)
                    .map_err(PixelDispatchError::Backend)?;
                if owner != Some(target.window) {
                    return Err(stale(
                        "the bound window is no longer the target application's window on top at \
                         the resolved point"
                            .to_string(),
                    ));
                }
                let geometry = session
                    .window_geometry(target.window)
                    .map_err(PixelDispatchError::Backend)?;
                if (f64::from(geometry.origin.0), f64::from(geometry.origin.1))
                    != target.window_origin
                    || (f64::from(geometry.size.0), f64::from(geometry.size.1))
                        != target.window_size
                {
                    return Err(stale(
                        "the bound window moved or resized between planning and dispatch, so the \
                         converted window coordinates now name somewhere else"
                            .to_string(),
                    ));
                }
            }
            // Keystrokes convert no coordinates, so a window that moved is still the right window.
            // What has to hold is that it is still the *only* candidate: an application that
            // opened a second window since planning is one this backend may no longer choose for.
            None => {
                let windows = session
                    .windows_for_pid(target.process_identifier)
                    .map_err(PixelDispatchError::Backend)?;
                if windows != [target.window] {
                    return Err(stale(format!(
                        "the target application no longer has exactly the one top-level window \
                         this plan was bound to; it now has {}",
                        windows.len()
                    )));
                }
            }
        }
        let Some(aim) = &target.aim else {
            return Ok(());
        };
        let extents = match self.element_extents(&aim.handle) {
            Ok(extents) => extents,
            // A retained reference the backend can no longer resolve is exactly a stale target:
            // there is nothing left to revalidate, so nothing may be sent.
            Err(
                BackendError::Operation {
                    operation, message, ..
                }
                | BackendError::StaleHandle { operation, message },
            ) if operation == RESOLVE_HANDLE => {
                return Err(stale(format!(
                    "the resolved element can no longer be reached: {message}"
                )));
            }
            Err(error) => return Err(PixelDispatchError::Backend(error)),
        };
        match extents {
            Some(extents) if covers(extents, aim.screen_point) => Ok(()),
            Some(_) => Err(stale(
                "the resolved element no longer covers the point this plan aimed at".to_string(),
            )),
            None => Err(stale(
                "the resolved element no longer reports on-screen extents".to_string(),
            )),
        }
    }

    /// Delivers one revalidated plan, and reads the background invariants around it.
    fn deliver(
        &mut self,
        target: &PixelTarget,
        send: impl FnOnce(&X11Session) -> Result<(), BackendError>,
    ) -> Result<PixelDispatch, PixelDispatchError> {
        self.revalidate(target)?;
        let session = match &self.input {
            InputSession::Available(session) => session.as_ref(),
            InputSession::Unavailable(reason) => return Err(stale((*reason).to_string())),
        };
        let before = observe(session).map_err(PixelDispatchError::Backend)?;
        send(session).map_err(PixelDispatchError::Backend)?;
        std::thread::sleep(PIXEL_SETTLE);
        let after = observe(session).map_err(PixelDispatchError::Backend)?;
        Ok(PixelDispatch {
            // The X server processed every send request — which is the only completion this
            // mechanism has. Whether the toolkit acted on them is what the acceptance table was
            // measured to answer, and is never observed here.
            complete: true,
            partial: None,
            frontmost_unchanged: before.frontmost == after.frontmost,
            input_focus_unchanged: before.input_focus == after.input_focus,
            pointer_unchanged: before.pointer == after.pointer,
        })
    }
}

fn stale(reason: String) -> PixelDispatchError {
    PixelDispatchError::Stale(reason)
}

fn observe(session: &X11Session) -> Result<SessionState, BackendError> {
    let pointer = session.pointer_location()?;
    Ok(SessionState {
        // Compared as integers because that is what the X server stores; a float round trip would
        // make the comparison depend on how the reading was formatted.
        pointer: (pointer.0 as i32, pointer.1 as i32),
        input_focus: session.input_focus()?,
        frontmost: session.active_window()?,
    })
}

impl BackgroundPixelInput for LinuxBackend {
    fn capture_visuals(
        &mut self,
        app: &AppQuery,
        screenshot: bool,
        screen_text: bool,
    ) -> Result<VisualObservation, BackendError> {
        if let ScreenshotProvider::Unavailable(reason) = &self.screenshot {
            return Err(screenshot_error(reason));
        }
        let identity = self
            .ask(|r| Command::Identity(app.clone(), r))?
            .ok_or_else(|| operation("capture X11 window", "no AT-SPI application matched"))?;
        let process_id = self
            .lookup(|candidate| (candidate.identity == identity).then_some(candidate.process_id))?
            .ok_or_else(|| {
                operation(
                    "capture X11 window",
                    "the matched application has no process id",
                )
            })?;
        let (captured, window) = match &self.screenshot {
            ScreenshotProvider::X11(session) => session.screenshot_for_pid(process_id)?,
            ScreenshotProvider::Unavailable(reason) => {
                return Err(screenshot_error(reason));
            }
        };
        let recognized_text = if screen_text {
            crate::ocr::recognize_png(
                &captured.bytes,
                (captured.width, captured.height),
                captured.frame,
            )?
        } else {
            Vec::new()
        };
        // Every recognized frame was placed against this window's geometry, so the window travels
        // with them. Re-deriving it later would repeat a selection that can answer differently.
        let source_window = SourceWindow {
            id: window,
            frame: captured.frame,
        };
        Ok(VisualObservation {
            screenshot: screenshot.then_some(captured),
            recognized_text,
            source_window: Some(source_window),
        })
    }
    fn plan_pixel_click(
        &mut self,
        application: &str,
        handle: &SnapshotHandle,
        point: (f64, f64),
    ) -> Result<PixelPlan, BackendError> {
        let screen = (coordinate(point.0), coordinate(point.1));
        let mut target = match self.bind_window(application, PixelAction::Click, Some(screen))? {
            PixelPlan::Bound(target) => target,
            unavailable => return Ok(unavailable),
        };
        let session = match &self.input {
            InputSession::Available(session) => session.as_ref(),
            InputSession::Unavailable(reason) => return Ok(PixelPlan::unavailable(*reason)),
        };
        let window_point = session.window_point(target.window, screen)?;
        target.aim = Some(PixelAim {
            handle: handle.clone(),
            screen_point: point,
            window_point: (window_point.0.into(), window_point.1.into()),
        });
        Ok(PixelPlan::Bound(target))
    }

    fn plan_pixel_keyboard(&mut self, application: &str) -> Result<PixelPlan, BackendError> {
        self.bind_window(application, PixelAction::Keyboard, None)
    }

    fn dispatch_pixel_click(
        &mut self,
        target: &PixelTarget,
    ) -> Result<PixelDispatch, PixelDispatchError> {
        let Some(aim) = target.aim.as_ref() else {
            return Err(PixelDispatchError::Backend(operation(
                "deliver a background click",
                "the plan carries no aimed point",
            )));
        };
        let window = target.window;
        let variant = target.variant;
        let window_point = (
            coordinate(aim.window_point.0),
            coordinate(aim.window_point.1),
        );
        let screen = (
            coordinate(aim.screen_point.0),
            coordinate(aim.screen_point.1),
        );
        self.deliver(target, move |session| {
            session.send_click(window, window_point, screen, variant)
        })
    }

    fn dispatch_pixel_keyboard(
        &mut self,
        target: &PixelTarget,
        intent: KeyboardIntent<'_>,
    ) -> Result<PixelDispatch, PixelDispatchError> {
        let window = target.window;
        let variant = target.variant;
        self.deliver(target, move |session| {
            session.send_keyboard(window, intent, variant)
        })
    }
}

fn retained_object<'a>(
    retained: &'a HashMap<String, Vec<ObjectRefOwned>>,
    handle: &SnapshotHandle,
) -> Result<&'a ObjectRefOwned, BackendError> {
    let (snapshot, index) = handle
        .0
        .split_once(':')
        .ok_or_else(|| operation(RESOLVE_HANDLE, "malformed handle"))?;
    let index: usize = index
        .parse()
        .map_err(|_| operation(RESOLVE_HANDLE, "malformed handle"))?;
    retained
        .get(snapshot)
        .and_then(|refs| refs.get(index))
        .ok_or_else(|| BackendError::StaleHandle {
            operation: RESOLVE_HANDLE.into(),
            message: "stale or evicted AT-SPI reference".into(),
        })
}

struct Actor {
    connection: zbus::Connection,
    /// The session bus, kept past bus discovery because `org.a11y.Status` lives there and is what
    /// explains an application that is missing rather than thin.
    session: zbus::Connection,
    /// Applications this daemon has already asked to publish their tree.
    ///
    /// Activation is a one-way switch inside the application, so asking twice buys nothing, and
    /// an application that ignores the ask must not make every later `look` at it pay the wait.
    /// Keyed by AT-SPI identity, which carries the unique bus name: a restarted application owns a
    /// different one, so a stale entry can never suppress activation for the process that replaced
    /// it, and the set grows by one short string per application this daemon has ever captured.
    activated: HashSet<String>,
    retained: HashMap<String, Vec<ObjectRefOwned>>,
}
impl Actor {
    /// Opens the one accessibility-bus connection this backend uses, by asking the session bus
    /// where that bus lives.
    ///
    /// Deliberately hand-built rather than taken from `atspi`'s `AccessibilityConnection`. That
    /// constructor also stands up a peer-to-peer subsystem: it asks every registered application
    /// for a private socket address, opens a second D-Bus connection to each one that answers, and
    /// leaves a task repeating that on every name-owner change. This backend never reads a peer.
    /// It addresses every proxy by explicit destination over this single connection, which is the
    /// mechanism AXN-41 established as the one that actually crosses embedded-application
    /// boundaries. The peer subsystem was therefore cost without benefit, and it failed loudly
    /// against any participant that answers with an empty address — a running screen reader among
    /// them.
    async fn connect() -> Result<Self, BackendError> {
        let session = zbus::Connection::session()
            .await
            .map_err(|e| operation("connect session bus", e))?;
        let address = BusProxy::new(&session)
            .await
            .map_err(|e| operation("locate accessibility bus", e))?
            .get_address()
            .await
            .map_err(|e| operation("locate accessibility bus", e))?;
        let connection = zbus::connection::Builder::address(address.as_str())
            .map_err(|e| operation("connect AT-SPI", e))?
            .build()
            .await
            .map_err(|e| operation("connect AT-SPI", e))?;
        Ok(Self {
            connection,
            session,
            activated: HashSet::new(),
            retained: HashMap::new(),
        })
    }
    /// The registry's root accessible.
    ///
    /// Property caching is off because the registry implements the D-Bus properties interface
    /// incompletely, so a caching proxy fails to build against it.
    async fn registry(&self) -> Result<AccessibleProxy<'_>, zbus::Error> {
        AccessibleProxy::builder(&self.connection)
            .destination(REGISTRY)?
            .cache_properties(CacheProperties::No)
            .build()
            .await
    }
    async fn run(&mut self, rx: mpsc::Receiver<Command>) {
        while let Ok(command) = rx.recv() {
            match command {
                Command::Enumerate(r) => {
                    let _ = r.send(self.enumerate().await);
                }
                Command::Identities(r) => {
                    let _ = r.send(self.identities().await);
                }
                Command::Identity(q, r) => {
                    let _ = r.send(self.identity_of(&q).await);
                }
                Command::Capture(q, bounds, r) => {
                    let _ = r.send(self.capture(q, bounds).await);
                }
                Command::RetainsHandle(h, r) => {
                    let _ = r.send(Ok(self.object(&h).is_ok()));
                }
                Command::CaptureChildPage(h, request, r) => {
                    let _ = r.send(self.capture_child_page(&h, request).await);
                }
                Command::AccessibilityEnabled(r) => {
                    let _ = r.send(Ok(self.accessibility_enabled().await));
                }
                Command::Invoke(h, a, r) => {
                    let _ = r.send(self.invoke(&h, &a).await);
                }
                Command::Read(h, r) => {
                    let _ = r.send(self.read(&h).await);
                }
                Command::Set(h, v, r) => {
                    let _ = r.send(self.set(&h, &v).await);
                }
                Command::Focus(h, r) => {
                    let _ = r.send(self.focus(&h).await);
                }
                Command::Toolkit(a, r) => {
                    let _ = r.send(self.toolkit_of(&a).await);
                }
                Command::Extents(h, r) => {
                    let _ = r.send(self.extents(&h).await);
                }
                Command::PointEvidence(pid, point, r) => {
                    let _ = r.send(self.point_evidence(pid, point).await);
                }
                Command::FocusedEvidence(pid, r) => {
                    let _ = r.send(self.focused_evidence(pid).await);
                }
                Command::RecordedIdentity(pid, r) => {
                    let _ = r.send(self.recorded_identity(pid).await);
                }
                Command::Hit(pid, point, r) => {
                    let _ = r.send(self.hit(pid, point).await);
                }
            }
        }
    }
    async fn roots(&self) -> Result<Vec<ObjectRefOwned>, BackendError> {
        let registry = timeout("registry", self.registry()).await?;
        let answered = timeout("enumerate applications", registry.get_children()).await?;
        Ok(published(answered).0)
    }
    /// The children a provider actually has, and whether it withheld any.
    async fn children(&self, object: &ObjectRefOwned) -> Result<Vec<ObjectRefOwned>, BackendError> {
        let proxy = timeout(
            "accessible proxy",
            object.as_accessible_proxy(&self.connection),
        )
        .await?;
        timeout("children", proxy.get_children()).await
    }
    /// Every application on the bus — or, when there are none and the session explains why, that
    /// explanation. A caller wondering where their applications went reaches this before capture.
    async fn enumerate(&self) -> Result<Vec<Application>, BackendError> {
        let identities = self.identities().await?;
        let mut out = Vec::new();
        for object in self.roots().await? {
            let proxy = timeout(
                "application proxy",
                object.as_accessible_proxy(&self.connection),
            )
            .await?;
            let name = timeout("application name", proxy.name()).await?;
            let identifier = identity(&object);
            let process_id = identities
                .iter()
                .find(|candidate| candidate.identity == identifier)
                .map(|candidate| candidate.process_id);
            out.push(Application {
                process_id,
                name,
                identifier: Some(identifier),
                menu_bars: Vec::new(),
                windows: vec![],
            });
        }
        if out.is_empty()
            && let Some(explained) = nothing_on_the_bus(self.accessibility_enabled().await)
        {
            return Err(explained);
        }
        Ok(out)
    }
    /// Every AT-SPI application paired with the process that owns it.
    ///
    /// An application that cannot be asked for its process id is skipped rather than failing the
    /// whole read: one application exiting mid-enumeration must not blind the backend to the rest
    /// of the session.
    async fn identities(&self) -> Result<Vec<AppIdentity>, BackendError> {
        let dbus = timeout("D-Bus proxy", DBusProxy::new(&self.connection)).await?;
        let mut out = Vec::new();
        for object in self.roots().await? {
            let Some(bus) = object.name().cloned() else {
                continue;
            };
            let process_id = timeout(
                "application process id",
                dbus.get_connection_unix_process_id(BusName::Unique(bus)),
            )
            .await;
            if let Ok(process_id) = process_id {
                out.push(AppIdentity {
                    identity: identity(&object),
                    process_id,
                });
            }
        }
        Ok(out)
    }
    /// The canonical identity of the application a query names, matched by exactly the rules
    /// capture uses, so one request names one application across every tool.
    async fn identity_of(&self, q: &AppQuery) -> Result<Option<String>, BackendError> {
        Ok(self.select(q).await?.map(|(object, _)| identity(&object)))
    }
    /// `Ok(None)` is "nothing matched", which is a different answer from a failure to look.
    ///
    /// One application that will not say its name fails only a lookup it could have answered. A
    /// process query compares process identities first and reads the name of the match alone; a
    /// name query skips an unreadable application and reports the failure only when nothing else
    /// matched exactly, since the unreadable one might then have been the answer. Failing the whole
    /// lookup on the first slow provider made every recorded click while it was slow disappear.
    async fn select(&self, q: &AppQuery) -> Result<Option<(ObjectRefOwned, String)>, BackendError> {
        let identities = if q.process_id.is_some() {
            self.identities().await?
        } else {
            Vec::new()
        };
        let mut partial = None;
        let mut unread = None;
        for object in self.roots().await? {
            let object_identity = identity(&object);
            let process_match = q.process_id.is_some_and(|wanted| {
                identities.iter().any(|candidate| {
                    candidate.identity == object_identity && candidate.process_id == wanted
                })
            });
            if q.process_id.is_some() && !process_match {
                continue;
            }
            let name = match self.application_name(&object).await {
                Ok(name) => name,
                Err(error) => {
                    unread.get_or_insert(error);
                    continue;
                }
            };
            let id_match = q
                .identifier
                .as_deref()
                .is_some_and(|id| id == identity(&object));
            let exact = q
                .name
                .as_deref()
                .is_some_and(|n| name.eq_ignore_ascii_case(n));
            if q.process_id
                .map_or(process_match || id_match || exact, |_| process_match)
            {
                return Ok(Some((object, name)));
            }
            if q.process_id.is_none()
                && partial.is_none()
                && q.name
                    .as_deref()
                    .is_some_and(|n| name.to_lowercase().contains(&n.to_lowercase()))
            {
                partial = Some((object, name));
            }
        }
        match unread {
            Some(error) => Err(error),
            None => Ok(partial),
        }
    }

    async fn application_name(&self, object: &ObjectRefOwned) -> Result<String, BackendError> {
        let proxy = timeout(
            "application proxy",
            object.as_accessible_proxy(&self.connection),
        )
        .await?;
        timeout("application name", proxy.name()).await
    }
    async fn capture(
        &mut self,
        q: AppQuery,
        bounds: CaptureBounds,
    ) -> Result<Snapshot, BackendError> {
        let Some((root, name)) = self.select(&q).await? else {
            return Err(no_application_matched(self.accessibility_enabled().await));
        };
        let identifier = identity(&root);
        let process_id = self
            .identities()
            .await?
            .into_iter()
            .find(|candidate| candidate.identity == identifier)
            .map(|candidate| candidate.process_id);
        if !self.activated.contains(&identifier) && self.wake_provider(&root).await {
            self.activated.insert(identifier.clone());
        }
        let identifier = Some(identifier);
        let mut refs = Vec::new();
        let mut remaining = MAX_NODES;
        let max_depth = bounds.child_depth.unwrap_or(MAX_DEPTH).min(MAX_DEPTH);
        let node = self
            .node(root, 0, max_depth, &mut remaining, &mut refs)
            .await?;
        let snapshot = Snapshot::new(Application {
            process_id,
            name,
            identifier,
            menu_bars: Vec::new(),
            windows: vec![Window {
                title: node.name.clone(),
                root: node,
            }],
        });
        self.retained.clear();
        self.retained.insert(snapshot.id.0.clone(), refs);
        Ok(snapshot)
    }
    async fn capture_child_page(
        &mut self,
        handle: &SnapshotHandle,
        request: ChildPageRequest,
    ) -> Result<ChildPageCapture, BackendError> {
        let object = self.object(handle)?.clone();
        let proxy = timeout(
            "accessible proxy",
            object.as_accessible_proxy(&self.connection),
        )
        .await?;
        let answered = timeout("children", proxy.get_children()).await?;
        let claimed = answered.len();
        let withheld = answered.iter().filter(|child| child.is_null()).count();
        let total = (withheld == 0).then_some(claimed);
        let (selected, offset, limit) = child_page(answered, request.offset, request.limit);
        let (selected, _) = published(selected);

        let snapshot_id = axon_core::SnapshotId::fresh();
        let mut refs = Vec::new();
        let mut remaining = MAX_NODES;
        let mut parent = self.node(object, 0, 0, &mut remaining, &mut refs).await?;
        parent.child_count = Some(claimed - withheld);
        parent.truncation_reason = incompleteness(false, false, withheld > 0);

        let descendant_depth = if request.include_descendants {
            MAX_DEPTH
        } else {
            0
        };
        let mut captured = Vec::with_capacity(selected.len());
        for child in selected {
            if remaining == 0 {
                parent.truncation_reason = incompleteness(true, false, withheld > 0);
                break;
            }
            captured.push(
                self.node(child, 0, descendant_depth, &mut remaining, &mut refs)
                    .await?,
            );
        }
        self.retained.clear();
        self.retained.insert(snapshot_id.0.clone(), refs);
        Ok(ChildPageCapture {
            snapshot: snapshot_id,
            parent,
            offset,
            limit,
            total,
            children: captured,
        })
    }
    /// Asks a provider that is withholding its tree to publish it, then waits boundedly for that.
    ///
    /// Chromium and everything embedding it — Electron, and Chromium-backed webviews — publish an
    /// application root and a window whose only child is AT-SPI's null reference until an assistive
    /// technology asks a node for its attributes or its relations. Either call reaches
    /// `AXPlatform::OnExtendedPropertiesUsedInWebContent` in Chromium, which is what turns the
    /// web-content accessibility mode on; the tree is then built in the renderer and pushed across,
    /// so the touch has to be followed by a wait rather than trusted to have already taken effect.
    ///
    /// Registering an AT-SPI event listener is not what does this, whatever the folklore says: the
    /// 2026-08-08 probe in `docs/cross-platform.md` found registration changes nothing observable
    /// about these applications. Nor can activation live on the readiness path, because the trigger
    /// is a call into one application's own tree. It belongs to the capture of that application,
    /// exactly like the MSAA touch the Windows backend performs before capturing a WebView2 target.
    ///
    /// A provider that never publishes costs its first capture the timeout and is then reported as
    /// it answers, carrying [`CHILD_NOT_PUBLISHED`] rather than passing for a complete empty tree.
    /// Later captures of it skip this entirely, because the caller remembers having asked.
    ///
    /// Returns whether the ask reached the application, which is what the caller may remember. A
    /// reply, an error reply, and a timeout on this side all count: the call was delivered, and
    /// the switch inside the application has been thrown or declined on its own terms. Only
    /// failing to build the proxy means nothing was sent, and remembering that as an ask would
    /// suppress activation for that application for the rest of the daemon's life.
    async fn wake_provider(&self, root: &ObjectRefOwned) -> bool {
        let Ok(proxy) = timeout(
            "accessible proxy",
            root.as_accessible_proxy(&self.connection),
        )
        .await
        else {
            return false;
        };
        // The reply is discarded because the call itself is the signal, and a provider that does
        // not implement attributes is not one that needed waking.
        let _ = timeout("attributes", proxy.get_attributes()).await;
        let deadline = Instant::now() + ACTIVATION_TIMEOUT;
        while self.withholding(root).await && Instant::now() < deadline {
            tokio::time::sleep(ACTIVATION_POLL).await;
        }
        true
    }
    /// Whether this application is still claiming a tree it has not published.
    ///
    /// Two levels deep, which is the shape the probe measured: the application root holds windows,
    /// and a window claims a child and answers with nothing but the null reference. It is the wait
    /// condition and nothing more — a provider that parks the null reference deeper than this ends
    /// the wait early rather than being missed, because the walk that follows carries
    /// [`CHILD_NOT_PUBLISHED`] on whichever node withheld, wherever it sits.
    ///
    /// Costs one round trip per window per poll, so a many-windowed application spends a few
    /// hundred D-Bus calls across a full wait. That is the price of the case it exists for, and it
    /// is paid once per application.
    async fn withholding(&self, root: &ObjectRefOwned) -> bool {
        let Ok(answered) = self.children(root).await else {
            return false;
        };
        let (windows, dropped) = published(answered);
        if published_nothing(&windows, dropped) {
            return true;
        }
        for window in &windows {
            if self.children(window).await.is_ok_and(|answered| {
                let (kids, dropped) = published(answered);
                published_nothing(&kids, dropped)
            }) {
                return true;
            }
        }
        false
    }

    /// Whether this session has accessibility switched on, or `None` when the bus will not say.
    async fn accessibility_enabled(&self) -> Option<bool> {
        let properties = PropertiesProxy::builder(&self.session)
            .destination("org.a11y.Bus")
            .ok()?
            .path("/org/a11y/bus")
            .ok()?
            .build()
            .await
            .ok()?;
        let status = InterfaceName::try_from("org.a11y.Status").ok()?;
        let value = timeout("accessibility status", properties.get(status, "IsEnabled"))
            .await
            .ok()?;
        bool::try_from(value).ok()
    }
    fn node<'a>(
        &'a self,
        object: ObjectRefOwned,
        depth: usize,
        max_depth: usize,
        remaining: &'a mut usize,
        refs: &'a mut Vec<ObjectRefOwned>,
    ) -> Pin<Box<dyn Future<Output = Result<Node, BackendError>> + 'a>> {
        Box::pin(async move {
            if *remaining == 0 {
                return Err(operation("capture", NODE_LIMIT_REACHED));
            }
            *remaining -= 1;
            refs.push(object.clone());
            let proxy = timeout(
                "accessible proxy",
                object.as_accessible_proxy(&self.connection),
            )
            .await?;
            let role = timeout("role", proxy.get_role_name()).await?;
            let name = timeout("name", proxy.name())
                .await
                .ok()
                .filter(|s| !s.is_empty());
            let description = timeout("description", proxy.description())
                .await
                .ok()
                .filter(|s| !s.is_empty());
            let state = timeout("state", proxy.get_state()).await.ok();
            let proxies = timeout("interfaces", proxy.proxies()).await.ok();
            let actions = if let Some(p) = &proxies {
                match timeout("action interface", p.action()).await {
                    Ok(a) => timeout("actions", a.get_actions())
                        .await
                        .map(|v| v.into_iter().map(|x| x.name).collect())
                        .unwrap_or_default(),
                    Err(_) => vec![],
                }
            } else {
                vec![]
            };
            let value = if let Some(p) = &proxies {
                match timeout("text interface", p.text()).await {
                    Ok(t) => timeout("text", t.get_text(0, -1)).await.ok(),
                    Err(_) => None,
                }
            } else {
                None
            };
            let frame = if let Some(p) = &proxies {
                match timeout("component interface", p.component()).await {
                    Ok(c) => timeout("extents", c.get_extents(CoordType::Screen))
                        .await
                        .ok()
                        .and_then(|(x, y, w, h)| {
                            (w > 0 && h > 0).then_some(axon_core::Rect {
                                x: x.into(),
                                y: y.into(),
                                width: w.into(),
                                height: h.into(),
                            })
                        }),
                    Err(_) => None,
                }
            } else {
                None
            };
            let editable = if let Some(p) = &proxies {
                timeout("editable text interface", p.editable_text())
                    .await
                    .is_ok()
            } else {
                false
            };
            let depth_limit_reached = depth >= max_depth;
            let asked = !depth_limit_reached && *remaining > 0;
            let answered = if asked {
                timeout("children", proxy.get_children())
                    .await
                    .unwrap_or_default()
            } else {
                vec![]
            };
            let (children_refs, dropped) = published(answered);
            // A node nobody asked about has no child count, rather than a count of zero. Saying it
            // is childless is the same lie as reporting a withheld subtree as an empty one.
            let child_count = asked.then_some(children_refs.len());
            let mut children = Vec::new();
            for child in children_refs {
                if *remaining == 0 {
                    break;
                }
                children.push(
                    self.node(child, depth + 1, max_depth, remaining, refs)
                        .await?,
                );
            }
            // The naming fields come from the same mapping recording evidence is built from, so a
            // recorded target is matched against a capture that describes the element in the same
            // words.
            let described = crate::recording::ElementDescription {
                role,
                name,
                description,
                identifier: identity(&object),
                actions,
            };
            Ok(Node {
                value,
                frame,
                editable,
                focused: state.map(|state| state.contains(State::Focused)),
                enabled: state.map(|state| state.contains(State::Enabled)),
                children,
                child_count,
                truncation_reason: incompleteness(
                    *remaining == 0,
                    depth_limit_reached,
                    dropped > 0,
                ),
                ..described.into_node()
            })
        })
    }
    fn object(&self, handle: &SnapshotHandle) -> Result<&ObjectRefOwned, BackendError> {
        retained_object(&self.retained, handle)
    }
    async fn invoke(&self, h: &SnapshotHandle, requested: &str) -> Result<(), BackendError> {
        let object = self.object(h)?.clone();
        let proxy = timeout(
            "accessible proxy",
            object.as_accessible_proxy(&self.connection),
        )
        .await?;
        let action = timeout(
            "action interface",
            timeout("interfaces", proxy.proxies()).await?.action(),
        )
        .await?;
        let actions = timeout("actions", action.get_actions()).await?;
        let index = actions
            .iter()
            .position(|a| a.name.eq_ignore_ascii_case(requested))
            .ok_or_else(|| {
                capability(
                    Capability::Invoke,
                    "target does not expose the requested action",
                )
            })?;
        if timeout("invoke", action.do_action(index as i32)).await? {
            Ok(())
        } else {
            Err(operation("invoke", "provider rejected action"))
        }
    }
    /// What an application declares about itself: the toolkit implementing its interface, and that
    /// toolkit's version.
    ///
    /// This is the whole signature the pixel rung's acceptance table is keyed on. It is read from
    /// the application rather than inferred from `WM_CLASS` or from the libraries the process
    /// loaded, because those are guesses wearing a probe's clothes: an application says what it is
    /// built with, and nothing else on the system does.
    ///
    /// `Ok(None)` means the application named no toolkit — either it is gone, or it declares
    /// nothing — which refuses the rung rather than failing the request.
    async fn toolkit_of(&self, application: &str) -> Result<Option<pixel::Toolkit>, BackendError> {
        let found = self
            .roots()
            .await?
            .into_iter()
            .find(|object| identity(object) == application);
        let Some(root) = found else {
            return Ok(None);
        };
        let proxy = timeout(
            "application proxy",
            root.as_accessible_proxy(&self.connection),
        )
        .await?;
        let interfaces = timeout("interfaces", proxy.proxies()).await?;
        let application = timeout("application interface", interfaces.application()).await?;
        // The properties are read leniently and the interface is not. A provider that does not
        // implement `Application` at all is an operational surprise worth reporting; one that
        // implements it and declines to name a toolkit has simply given no signature, and the
        // acceptance table already refuses that by name.
        let name = timeout("toolkit name", application.toolkit_name())
            .await
            .unwrap_or_default();
        let version = timeout("toolkit version", application.version())
            .await
            .unwrap_or_default();
        Ok((!name.is_empty()).then_some(pixel::Toolkit { name, version }))
    }

    /// A retained element's extents on screen, read fresh.
    ///
    /// The revalidation the pixel rung owes its target, and the freshness check the foreground
    /// rung makes before it moves the real cursor. `Ok(None)` means the element reports no
    /// on-screen rectangle at all, which is as disqualifying as reporting the wrong one.
    async fn extents(&self, h: &SnapshotHandle) -> Result<Option<Rect>, BackendError> {
        let object = self.object(h)?.clone();
        let proxy = timeout(
            "accessible proxy",
            object.as_accessible_proxy(&self.connection),
        )
        .await?;
        let interfaces = timeout("interfaces", proxy.proxies()).await?;
        let component = timeout("component interface", interfaces.component()).await?;
        let (x, y, width, height) =
            timeout("extents", component.get_extents(CoordType::Screen)).await?;
        Ok((width > 0 && height > 0).then_some(Rect {
            x: x.into(),
            y: y.into(),
            width: width.into(),
            height: height.into(),
        }))
    }

    async fn read(&self, h: &SnapshotHandle) -> Result<Option<String>, BackendError> {
        let object = self.object(h)?.clone();
        let proxy = timeout(
            "accessible proxy",
            object.as_accessible_proxy(&self.connection),
        )
        .await?;
        let p = timeout("interfaces", proxy.proxies()).await?;
        if let Ok(text) = timeout("text interface", p.text()).await {
            return timeout("read text", text.get_text(0, -1)).await.map(Some);
        }
        if let Ok(value) = timeout("value interface", p.value()).await {
            return timeout("read value", value.current_value())
                .await
                .map(|v| Some(v.to_string()));
        }
        Ok(None)
    }
    async fn set(&self, h: &SnapshotHandle, content: &str) -> Result<(), BackendError> {
        let object = self.object(h)?.clone();
        let proxy = timeout(
            "accessible proxy",
            object.as_accessible_proxy(&self.connection),
        )
        .await?;
        let p = timeout("interfaces", proxy.proxies()).await?;
        let editable = timeout("editable text interface", p.editable_text())
            .await
            .map_err(|_| capability(Capability::SetValue, "target is not editable"))?;
        if timeout("set text", editable.set_text_contents(content)).await? {
            Ok(())
        } else {
            Err(operation("set text", "provider rejected edit"))
        }
    }
    async fn focus(&self, h: &SnapshotHandle) -> Result<(), BackendError> {
        let object = self.object(h)?.clone();
        let proxy = timeout(
            "accessible proxy",
            object.as_accessible_proxy(&self.connection),
        )
        .await?;
        let p = timeout("interfaces", proxy.proxies()).await?;
        let component = timeout("component interface", p.component()).await?;
        if timeout("focus", component.grab_focus()).await? {
            Ok(())
        } else {
            Err(operation("focus", "provider rejected focus"))
        }
    }

    // -- recording evidence and point lookup ---------------------------------------------------

    /// The application a process owns, together with the identity a recording names it by.
    ///
    /// The name and not a bus address, because `UserActionRecorder::target` writes
    /// `bundle_identifier.unwrap_or(name)` into the artifact's `app` field and replay resolves an
    /// `AppQuery` against it. A recorded action has to call an application what `look` calls it;
    /// axn/207 was exactly this divergence on macOS, where capture handed a resolver comparing
    /// process ids a bundle identifier and every recording came back with nothing in it.
    ///
    /// `bundle_identifier` stays `None`, and that is a statement rather than an omission: this
    /// backend has no durable application identity to put there. It spells one as an AT-SPI
    /// identity, which is a unique bus name and a per-session object path, and names one by
    /// whatever the toolkit publishes as the application name. Minting a third here would produce
    /// artifacts that resolve against nothing else in the daemon.
    async fn recorded_application(
        &self,
        pid: u32,
    ) -> Result<Option<(ObjectRefOwned, RecordedAppIdentity)>, BackendError> {
        let query = AppQuery {
            process_id: Some(pid),
            name: None,
            identifier: None,
        };
        Ok(self.select(&query).await?.map(|(object, name)| {
            let app = RecordedAppIdentity {
                name,
                bundle_identifier: None,
                process_id: Some(pid),
            };
            (object, app)
        }))
    }

    async fn recorded_identity(
        &self,
        pid: u32,
    ) -> Result<Option<RecordedAppIdentity>, BackendError> {
        Ok(self.recorded_application(pid).await?.map(|(_, app)| app))
    }

    async fn state_of(&self, object: &ObjectRefOwned) -> Option<atspi::StateSet> {
        let proxy = timeout(
            "accessible proxy",
            object.as_accessible_proxy(&self.connection),
        )
        .await
        .ok()?;
        timeout("state", proxy.get_state()).await.ok()
    }

    async fn name_of(&self, object: &ObjectRefOwned) -> Option<String> {
        let proxy = timeout(
            "accessible proxy",
            object.as_accessible_proxy(&self.connection),
        )
        .await
        .ok()?;
        timeout("name", proxy.name())
            .await
            .ok()
            .filter(|name| !name.is_empty())
    }

    /// The centre of an element on screen, for the point a recording falls back to.
    async fn centre_of(&self, object: &ObjectRefOwned) -> Option<RecordedPoint> {
        let proxy = timeout(
            "accessible proxy",
            object.as_accessible_proxy(&self.connection),
        )
        .await
        .ok()?;
        let component = timeout(
            "component interface",
            timeout("interfaces", proxy.proxies())
                .await
                .ok()?
                .component(),
        )
        .await
        .ok()?;
        let (x, y, width, height) = timeout("extents", component.get_extents(CoordType::Screen))
            .await
            .ok()?;
        (width > 0 && height > 0).then(|| RecordedPoint {
            x: f64::from(x) + f64::from(width) / 2.0,
            y: f64::from(y) + f64::from(height) / 2.0,
        })
    }

    /// One element, described in the portable terms a recording is made of.
    ///
    /// Native references never cross this boundary: everything here is a string a fresh capture of
    /// the same interface could be matched against, which is what lets a recorded target be
    /// re-resolved later against a tree this one knows nothing about.
    async fn element_evidence(
        &self,
        object: &ObjectRefOwned,
        window_title: Option<&str>,
    ) -> RecordedElementEvidence {
        self.describe(object).await.into_evidence(window_title)
    }

    /// The properties an element is identified by, read the way `node` reads them.
    ///
    /// Never its value: see [`crate::recording::ElementDescription::into_evidence`] for why a
    /// candidate does not carry one, and [`Self::focused_value`] for where the value a recording
    /// does need is read. A provider that will not answer leaves only the identifier, which is
    /// still enough for an evidence record that authors as a point.
    async fn describe(&self, object: &ObjectRefOwned) -> crate::recording::ElementDescription {
        let mut described = crate::recording::ElementDescription {
            identifier: identity(object),
            ..Default::default()
        };
        let Ok(proxy) = timeout(
            "accessible proxy",
            object.as_accessible_proxy(&self.connection),
        )
        .await
        else {
            return described;
        };
        described.role = timeout("role", proxy.get_role_name())
            .await
            .unwrap_or_default();
        described.name = timeout("name", proxy.name())
            .await
            .ok()
            .filter(|name| !name.is_empty());
        described.description = timeout("description", proxy.description())
            .await
            .ok()
            .filter(|description| !description.is_empty());
        if let Ok(proxies) = timeout("interfaces", proxy.proxies()).await
            && let Ok(action) = timeout("action interface", proxies.action()).await
        {
            described.actions = timeout("actions", action.get_actions())
                .await
                .map(|actions| actions.into_iter().map(|action| action.name).collect())
                .unwrap_or_default();
        }
        described
    }

    /// The complete text of the focused element, which is what a `setValue` is authored from, or
    /// `None` to have the burst authored as keystrokes.
    ///
    /// Read when a typed burst is flushed, the same moment shared core captures the snapshot that
    /// burst's target is resolved against. Through the Text interface, as `node` reads a value --
    /// but only from an element exposing `EditableText`, the interface [`Self::set`] writes through,
    /// for the reason [`crate::recording::authors_value`] gives.
    ///
    /// Never read from a sensitive element. The rule the observer sensitivity contract states is
    /// that a credential is never *read*, not that it is read and then dropped -- see
    /// `axon_core::evidence_value`, which states the same rule where the read is synchronous.
    async fn focused_value(&self, object: &ObjectRefOwned, sensitive: bool) -> Option<String> {
        if sensitive {
            return None;
        }
        let proxy = timeout(
            "accessible proxy",
            object.as_accessible_proxy(&self.connection),
        )
        .await
        .ok()?;
        let proxies = timeout("interfaces", proxy.proxies()).await.ok()?;
        let editable = timeout("editable text interface", proxies.editable_text())
            .await
            .is_ok();
        if !crate::recording::authors_value(sensitive, editable) {
            return None;
        }
        let text = timeout("text interface", proxies.text()).await.ok()?;
        timeout("text", text.get_text(0, -1)).await.ok()
    }

    /// The ancestry a recording carries, nearest first, capped at [`RECORDED_ANCESTRY`].
    async fn ancestry_evidence(
        &self,
        chain: &[ObjectRefOwned],
        window_title: Option<&str>,
    ) -> Vec<RecordedElementEvidence> {
        let mut candidates = Vec::new();
        for object in chain.iter().rev().take(RECORDED_ANCESTRY) {
            candidates.push(self.element_evidence(object, window_title).await);
        }
        candidates
    }

    /// The application's top-level windows, the one that says it is active first.
    ///
    /// Ordering rather than filtering: an application whose provider sets `STATE_ACTIVE` on nothing
    /// still has windows worth looking in, and a search that insisted on the state would find
    /// nothing at all there.
    async fn frames(&self, root: &ObjectRefOwned) -> Vec<ObjectRefOwned> {
        let (frames, _) = published(self.children(root).await.unwrap_or_default());
        let mut ordered: Vec<ObjectRefOwned> = Vec::with_capacity(frames.len());
        for frame in frames {
            let active = self
                .state_of(&frame)
                .await
                .is_some_and(|state| state.contains(State::Active));
            if active {
                ordered.insert(0, frame);
            } else {
                ordered.push(frame);
            }
        }
        ordered
    }

    /// The chain from a top-level window down to the deepest element at a screen point.
    ///
    /// Window first and leaf last, because shared core resolves the nearest *actionable* ancestor
    /// and needs what is above the leaf to do it.
    ///
    /// `GetAccessibleAtPoint` answers with a direct child rather than the deepest hit, so reaching
    /// a leaf means asking repeatedly until the provider stops descending. Screen coordinates are
    /// asked for first because that is the frame the event arrived in; a provider that answers only
    /// in window coordinates -- the AT-SPI proxies' own documentation warns that some do -- is
    /// asked again relative to the window it is in rather than being written off.
    async fn point_chain(&self, root: &ObjectRefOwned, point: (f64, f64)) -> Vec<ObjectRefOwned> {
        let x = point.0.round() as i32;
        let y = point.1.round() as i32;
        for frame in self.frames(root).await {
            let mut chain = vec![frame.clone()];
            let mut current = frame;
            for _ in 0..MAX_POINT_DESCENT {
                let Some(child) = self.child_at_point(&current, x, y).await else {
                    break;
                };
                if child.path_as_str() == current.path_as_str() {
                    break;
                }
                chain.push(child.clone());
                current = child;
            }
            // A window that answered with nothing is one the point is not in, which is the
            // ordinary case for every window of the application except one.
            if chain.len() > 1 {
                return chain;
            }
        }
        Vec::new()
    }

    async fn child_at_point(
        &self,
        object: &ObjectRefOwned,
        x: i32,
        y: i32,
    ) -> Option<ObjectRefOwned> {
        let proxy = timeout(
            "accessible proxy",
            object.as_accessible_proxy(&self.connection),
        )
        .await
        .ok()?;
        let component = timeout(
            "component interface",
            timeout("interfaces", proxy.proxies())
                .await
                .ok()?
                .component(),
        )
        .await
        .ok()?;
        let answered = timeout(
            "point lookup",
            component.get_accessible_at_point(x, y, CoordType::Screen),
        )
        .await
        .ok()
        .filter(|child| !child.is_null());
        if answered.is_some() {
            return answered;
        }
        let (origin_x, origin_y, _, _) =
            timeout("extents", component.get_extents(CoordType::Screen))
                .await
                .ok()?;
        timeout(
            "point lookup",
            component.get_accessible_at_point(x - origin_x, y - origin_y, CoordType::Window),
        )
        .await
        .ok()
        .filter(|child| !child.is_null())
    }

    /// The chain from a top-level window down to whatever holds focus, window first.
    ///
    /// **AT-SPI has no query for the focused element.** There is no equivalent of macOS's
    /// `AXFocusedUIElement` or of UI Automation's `GetFocusedElement`; the only mechanisms the bus
    /// offers are the focus *event* an assistive technology subscribes to, which this backend's
    /// actor cannot service while it is answering commands, and asking objects whether they say
    /// they are focused. So this searches, depth first, from the active window outwards.
    ///
    /// Bounded by the same node and depth limits a capture walk uses, because it is the same kind
    /// of walk over the same trees, and pruned by what a provider says is on screen: a subtree
    /// nobody can see holds nothing the user just typed into.
    async fn focus_chain(&self, root: &ObjectRefOwned) -> Vec<ObjectRefOwned> {
        let mut budget = MAX_NODES;
        let mut stack: Vec<Vec<ObjectRefOwned>> = self
            .frames(root)
            .await
            .into_iter()
            .rev()
            .map(|frame| vec![frame])
            .collect();
        while let Some(chain) = stack.pop() {
            if budget == 0 {
                break;
            }
            budget -= 1;
            let Some(object) = chain.last() else { continue };
            let state = self.state_of(object).await;
            if state
                .as_ref()
                .is_some_and(|state| state.contains(State::Focused))
            {
                return chain;
            }
            // Pruned only on a positive statement that this subtree is off screen. A provider that
            // answered nothing at all is descended into rather than written off, because losing a
            // subtree here means transcribing a password as plain text further up.
            if state.as_ref().is_some_and(|state| {
                !state.contains(State::Showing) && !state.contains(State::Visible)
            }) {
                continue;
            }
            if chain.len() >= MAX_DEPTH {
                continue;
            }
            let (children, _) = published(self.children(object).await.unwrap_or_default());
            for child in children.into_iter().rev() {
                let mut next = chain.clone();
                next.push(child);
                stack.push(next);
            }
        }
        Vec::new()
    }

    async fn point_evidence(
        &self,
        pid: u32,
        point: (f64, f64),
    ) -> Result<Option<RecordedTargetEvidence>, BackendError> {
        let Some((root, app)) = self.recorded_application(pid).await? else {
            return Ok(None);
        };
        let chain = self.point_chain(&root, point).await;
        let window_title = match chain.first() {
            Some(frame) => self.name_of(frame).await,
            None => None,
        };
        // A lookup that found nothing is not a failed recording. The event still happened, and an
        // evidence record carrying only its application and point still authors as a point target,
        // which is what shared core falls back to anyway when no candidate resolves.
        Ok(Some(RecordedTargetEvidence {
            candidates: self
                .ancestry_evidence(&chain, window_title.as_deref())
                .await,
            app,
            point: RecordedPoint {
                x: point.0,
                y: point.1,
            },
        }))
    }

    async fn focused_evidence(
        &self,
        pid: u32,
    ) -> Result<Option<RecordedFocusedEvidence>, BackendError> {
        let Some((root, app)) = self.recorded_application(pid).await? else {
            return Ok(None);
        };
        let chain = self.focus_chain(&root).await;
        let Some(focused) = chain.last().cloned() else {
            return Ok(None);
        };
        let window_title = match chain.first() {
            Some(frame) => self.name_of(frame).await,
            None => None,
        };
        let candidates = self
            .ancestry_evidence(&chain, window_title.as_deref())
            .await;
        let sensitive = candidates.first().is_some_and(|nearest| nearest.sensitive);
        Ok(Some(RecordedFocusedEvidence {
            value: self.focused_value(&focused, sensitive).await,
            target: RecordedTargetEvidence {
                app,
                // The centre of the focused element, so the point fallback a sensitive or
                // unresolvable field lands on is somewhere a replay could actually click.
                point: self.centre_of(&focused).await.unwrap_or_default(),
                candidates,
            },
        }))
    }

    async fn hit(&self, pid: u32, point: (f64, f64)) -> Result<Option<Node>, BackendError> {
        let Some((root, _)) = self.recorded_application(pid).await? else {
            return Ok(None);
        };
        let chain = self.point_chain(&root, point).await;
        let Some(deepest) = chain.last().cloned() else {
            return Ok(None);
        };
        // Depth zero: the element under the point, not the tree beneath it. A caller wanting that
        // asks `look` for the application, which is the walk built for it.
        let mut remaining = 1;
        let mut refs = Vec::new();
        self.node(deepest, 0, 0, &mut remaining, &mut refs)
            .await
            .map(Some)
    }
}
async fn timeout<T, E>(
    name: &str,
    future: impl Future<Output = Result<T, E>>,
) -> Result<T, BackendError>
where
    E: std::fmt::Display,
{
    tokio::time::timeout(CALL_TIMEOUT, future)
        .await
        .map_err(|_| operation(name, "timed out"))?
        .map_err(|e| operation(name, e))
}
/// Splits what a provider answered into the children that exist and the number of references it
/// returned in place of one.
///
/// AT-SPI's null reference means "no object", and it must never become a node: it implements no
/// interfaces, so asking it for a role answers `UnknownMethod` and fails the whole capture rather
/// than yielding an empty branch. Dropping it is therefore unconditional, and how many were
/// dropped is reported rather than discarded so that neither caller has to re-derive it.
fn published(children: Vec<ObjectRefOwned>) -> (Vec<ObjectRefOwned>, usize) {
    let claimed = children.len();
    let children: Vec<ObjectRefOwned> = children.into_iter().filter(|c| !c.is_null()).collect();
    let dropped = claimed - children.len();
    (children, dropped)
}

/// Whether a provider answered with nothing but null references: it claimed a subtree and
/// published none of it.
///
/// The strict reading, and the only one worth waiting on. A partial answer — real children
/// alongside a null — is reported through [`CHILD_NOT_PUBLISHED`] but never waited on, because a
/// hole in a child range will not fill in however long anyone stands there, and the wait costs
/// [`ACTIVATION_TIMEOUT`].
fn published_nothing(published: &[ObjectRefOwned], dropped: usize) -> bool {
    dropped > 0 && published.is_empty()
}

/// What a caller is owed about a subtree that is not complete.
///
/// Ordered by how total the statement is. A walk that stopped counting has nothing to say about
/// depth or about the provider; a walk that stopped descending never asked the provider anything,
/// so it cannot report withholding either.
fn incompleteness(
    node_limit_reached: bool,
    depth_limit_reached: bool,
    child_not_published: bool,
) -> Option<String> {
    match (node_limit_reached, depth_limit_reached, child_not_published) {
        (true, _, _) => Some(NODE_LIMIT_REACHED.into()),
        (false, true, _) => Some(DEPTH_LIMIT_REACHED.into()),
        (false, false, true) => Some(CHILD_NOT_PUBLISHED.into()),
        (false, false, false) => None,
    }
}

/// Why nothing matched, said with the session fact that most often explains it.
fn no_application_matched(accessibility_enabled: Option<bool>) -> BackendError {
    match accessibility_enabled {
        Some(false) => operation(
            "select application",
            format!("{NO_APPLICATION_MATCHED}; {ACCESSIBILITY_DISABLED}"),
        ),
        _ => operation("select application", NO_APPLICATION_MATCHED),
    }
}

/// Why an enumeration came back empty, when the session explains it.
///
/// An empty desktop is an ordinary answer and stays one. An empty desktop on a session with
/// accessibility switched off is a broken session, and saying so here reaches the caller before
/// they have guessed at an application name.
fn nothing_on_the_bus(accessibility_enabled: Option<bool>) -> Option<BackendError> {
    (accessibility_enabled == Some(false)).then(|| {
        operation(
            "enumerate applications",
            format!("{NOTHING_ON_THE_BUS}; {ACCESSIBILITY_DISABLED}"),
        )
    })
}

/// The identity string Axon uses for an AT-SPI object.
///
/// AT-SPI names an object by a `(bus name, object path)` pair, and the path alone is not unique.
/// Every application's root object sits at the same path, so an identity that dropped the bus name
/// would make every application look like every other one — and the foreground transaction decides
/// what to activate and what to give back by comparing exactly these strings. The same holds inside
/// one snapshot: an application's WebKit content lives on a different bus name with its own path
/// space, so paths alone can collide within a single captured tree.
fn identity(object: &ObjectRefOwned) -> String {
    match object.name_as_str() {
        Some(bus) => format!("{bus}{}", object.path_as_str()),
        None => object.path_as_str().to_string(),
    }
}

pub(crate) fn operation(name: &str, error: impl std::fmt::Display) -> BackendError {
    BackendError::Operation {
        operation: name.into(),
        message: error.to_string(),
        diagnostic: None,
    }
}
pub(crate) fn capability(capability: Capability, reason: &str) -> BackendError {
    BackendError::Capability {
        capability,
        reason: reason.into(),
        diagnostic: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        portal::{PackedFormat, PipeWireFrame, RestoreToken},
        screencast::{DriverError, ScreenCastDriver, StartedSession, StopController},
    };
    use atspi::ObjectRef;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn real(path: &'static str) -> ObjectRefOwned {
        ObjectRefOwned::from_static_str_unchecked(":1.7", path)
    }

    #[test]
    fn retains_handle_requires_exact_native_snapshot_and_index() {
        let object = real("/org/a11y/atspi/accessible/target");
        let mut retained = HashMap::from([("current".into(), vec![object.clone()])]);
        assert_eq!(
            retained_object(&retained, &SnapshotHandle("current:0".into())).unwrap(),
            &object
        );
        for handle in ["previous:0", "current:1", "current:18446744073709551615"] {
            assert!(
                matches!(
                    retained_object(&retained, &SnapshotHandle(handle.into())),
                    Err(BackendError::StaleHandle { .. })
                ),
                "{handle}"
            );
        }
        for handle in ["current", "current:no-index", "current:-1"] {
            assert!(
                retained_object(&retained, &SnapshotHandle(handle.into())).is_err(),
                "{handle}"
            );
        }
        retained.clear();
        retained.insert("page".into(), vec![object.clone()]);
        assert!(matches!(
            retained_object(&retained, &SnapshotHandle("current:0".into())),
            Err(BackendError::StaleHandle { .. })
        ));
        assert_eq!(
            retained_object(&retained, &SnapshotHandle("page:0".into())).unwrap(),
            &object
        );
        assert_eq!(retained.len(), 1);
    }

    fn null() -> ObjectRefOwned {
        ObjectRefOwned::new(ObjectRef::Null)
    }

    struct ImmediateStream;

    impl ScreenCastDriver for ImmediateStream {
        fn run(
            &mut self,
            _restore_token: Option<RestoreToken>,
            started: Arc<dyn Fn(StartedSession) + Send + Sync>,
            publish: Arc<dyn Fn(PipeWireFrame) + Send + Sync>,
            _stopped: Arc<StopController>,
        ) -> Result<(), DriverError> {
            started(StartedSession {
                restore_token: Some(RestoreToken::new("replacement")),
                source_id: Some("source".into()),
            });
            publish(PipeWireFrame {
                width: 1,
                height: 1,
                offset: 0,
                stride: 4,
                format: PackedFormat::Rgba,
                data: vec![1, 2, 3, 255],
            });
            thread::sleep(Duration::from_millis(100));
            Ok(())
        }
    }

    #[test]
    fn reauthorization_replaces_the_actor_before_starting_fresh_capture() {
        let created = Arc::new(AtomicUsize::new(0));
        let factory_created = created.clone();
        let directory = tempfile::tempdir().unwrap();
        let store = TokenStore::at(directory.path().join("token"));
        let factory: Arc<dyn Fn() -> ScreenCastActor + Send + Sync> = Arc::new(move || {
            factory_created.fetch_add(1, Ordering::SeqCst);
            ScreenCastActor::spawn_with_driver(store.clone(), ImmediateStream)
        });
        let provider = ScreenCaptureProvider::with_factory(factory);

        let capture = provider.capture(true).unwrap();

        assert_eq!(capture.image.width, 1);
        assert_eq!(created.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn child_pages_select_the_direct_range_before_traversal() {
        let (page, offset, limit) = child_page(vec![0, 1, 2, 3, 4], 2, Some(2));
        assert_eq!(page, [2, 3]);
        assert_eq!(offset, 2);
        assert_eq!(limit, 2);

        let (rest, offset, limit) = child_page(vec![0, 1, 2], 1, None);
        assert_eq!(rest, [1, 2]);
        assert_eq!(offset, 1);
        assert_eq!(limit, 2);

        let (empty, offset, limit) = child_page(vec![0, 1], 9, None);
        assert!(empty.is_empty());
        assert_eq!(offset, 2);
        assert_eq!(limit, 0);
    }

    #[test]
    fn a_page_total_is_authoritative_only_without_provider_holes() {
        let (published_children, dropped) = published(vec![
            real("/org/a11y/atspi/accessible/1"),
            null(),
            real("/org/a11y/atspi/accessible/2"),
        ]);
        assert_eq!((dropped == 0).then_some(published_children.len()), None);

        let (published_children, dropped) = published(vec![
            real("/org/a11y/atspi/accessible/1"),
            real("/org/a11y/atspi/accessible/2"),
        ]);
        assert_eq!((dropped == 0).then_some(published_children.len()), Some(2));
    }

    #[test]
    fn the_null_reference_is_never_a_child() {
        // Walking it is what fails a Chromium capture outright: it implements no interfaces, so
        // the role call that opens every node answers UnknownMethod.
        let (children, _) = published(vec![
            real("/org/a11y/atspi/accessible/1"),
            null(),
            real("/org/a11y/atspi/accessible/2"),
        ]);
        assert_eq!(children.len(), 2);
        assert!(children.iter().all(|c| !c.is_null()));
    }

    #[test]
    fn every_dropped_reference_is_reported_and_only_a_total_one_is_worth_waiting_on() {
        // The shape Chromium presents: children claimed, none published. Reported, and waited on.
        let (children, dropped) = published(vec![null()]);
        assert!(dropped > 0 && published_nothing(&children, dropped));

        // A partial answer is reported and never waited on. Saying nothing would let a window that
        // published a menu bar and withheld everything else pass for a window containing a menu
        // bar; waiting on it would spend the activation timeout on a hole that will not fill in.
        let (children, dropped) = published(vec![real("/org/a11y/atspi/accessible/1"), null()]);
        assert_eq!(children.len(), 1);
        assert!(dropped > 0);
        assert!(!published_nothing(&children, dropped));

        // A genuinely childless node is a different fact again, and stays silent.
        let (children, dropped) = published(vec![]);
        assert!(children.is_empty() && dropped == 0);
        assert!(!published_nothing(&children, dropped));
    }

    #[test]
    fn incompleteness_is_ordered_by_how_total_the_statement_is() {
        assert_eq!(incompleteness(false, false, false), None);
        assert_eq!(
            incompleteness(false, false, true).as_deref(),
            Some(CHILD_NOT_PUBLISHED)
        );
        // A node at the depth limit was never asked about its children, so it is neither empty nor
        // able to report anything about the provider — the failure this change exists to stop.
        assert_eq!(
            incompleteness(false, true, false).as_deref(),
            Some(DEPTH_LIMIT_REACHED)
        );
        assert_eq!(
            incompleteness(true, true, true).as_deref(),
            Some(NODE_LIMIT_REACHED),
            "a walk that stopped counting cannot also speak for depth or for the provider"
        );
    }

    #[test]
    fn a_session_with_accessibility_off_says_so_instead_of_blaming_the_name() {
        // Chromium and its embedders read org.a11y.Status.IsEnabled once at startup, so on such a
        // session they are absent rather than thin, and the bare refusals below would send the
        // caller looking for a typo.
        for (enabled, bare) in [
            (Some(false), false),
            (Some(true), true),
            (None::<bool>, true),
        ] {
            let BackendError::Operation { message, .. } = no_application_matched(enabled) else {
                panic!("a miss is an operation failure");
            };
            assert!(message.starts_with(NO_APPLICATION_MATCHED));
            assert_eq!(message.contains(ACCESSIBILITY_DISABLED), !bare);
        }
    }

    #[test]
    fn an_empty_bus_is_explained_only_when_the_session_explains_it() {
        // An empty desktop is an ordinary answer; an empty desktop with accessibility off is a
        // broken session, and enumerate is where someone looks before guessing at a name.
        let explained = nothing_on_the_bus(Some(false)).expect("a disabled session is explained");
        assert!(matches!(
            explained,
            BackendError::Operation { ref message, .. }
                if message.starts_with(NOTHING_ON_THE_BUS) && message.contains(ACCESSIBILITY_DISABLED)
        ));
        assert!(nothing_on_the_bus(Some(true)).is_none());
        assert!(nothing_on_the_bus(None).is_none());
    }

    const USABLE: SessionFacts = SessionFacts {
        record: true,
        wayland: false,
        x_display: true,
        window_manager: true,
        screenshot_windows: true,
        xtest: true,
    };

    #[test]
    fn global_input_needs_a_display_a_window_manager_and_xtest() {
        assert_eq!(input_restriction(USABLE), None);
        assert_eq!(
            input_restriction(SessionFacts {
                x_display: false,
                ..USABLE
            }),
            Some(NO_X_DISPLAY)
        );
        assert_eq!(
            input_restriction(SessionFacts {
                window_manager: false,
                ..USABLE
            }),
            Some(NO_WINDOW_MANAGER)
        );
        // An X server can answer everything else and still refuse to synthesize input. Nothing on
        // an ordinary desktop, and nothing in the Xvfb lane, produces this by accident, so the
        // decision is checked here rather than left to a runtime nobody runs.
        assert_eq!(
            input_restriction(SessionFacts {
                xtest: false,
                ..USABLE
            }),
            Some(NO_XTEST)
        );
    }

    #[test]
    fn screenshot_provider_selection_is_independent_of_input() {
        assert_eq!(
            screenshot_provider_kind(USABLE),
            ScreenshotProviderKind::X11
        );
        assert_eq!(
            screenshot_provider_kind(SessionFacts {
                screenshot_windows: false,
                ..USABLE
            }),
            ScreenshotProviderKind::Unavailable(NO_WINDOW_MANAGER)
        );
        assert_eq!(
            screenshot_provider_kind(SessionFacts {
                xtest: false,
                ..USABLE
            }),
            ScreenshotProviderKind::X11
        );
        assert_eq!(
            screenshot_provider_kind(SessionFacts {
                wayland: true,
                ..USABLE
            }),
            ScreenshotProviderKind::Unavailable(WAYLAND_SCREENSHOT)
        );
    }

    #[test]
    fn wayland_withholds_global_input_however_complete_the_x11_session_looks() {
        // XWayland satisfies every X11 fact here and still cannot see the focus that matters.
        assert_eq!(
            input_restriction(SessionFacts {
                wayland: true,
                ..USABLE
            }),
            Some(WAYLAND_SESSION)
        );
    }

    /// Observation asks for different facts than delivery does, and the difference is not cosmetic:
    /// a session with no window manager and no XTEST can still record everything the user types.
    #[test]
    fn observation_needs_a_display_and_record_and_nothing_else_x11_offers() {
        assert_eq!(observation_restriction(USABLE), None);
        assert_eq!(
            observation_restriction(SessionFacts {
                window_manager: false,
                xtest: false,
                ..USABLE
            }),
            None,
            "a session that cannot post input can still watch it"
        );
        assert_eq!(
            observation_restriction(SessionFacts {
                x_display: false,
                ..USABLE
            }),
            Some((reason::NO_X_DISPLAY, NO_X_DISPLAY))
        );
        // The Xvfb lane checks this against a real server rather than trusting the read; here the
        // decision itself is pinned, because a build of X without RECORD is something no ordinary
        // desktop produces by accident.
        assert_eq!(
            observation_restriction(SessionFacts {
                record: false,
                ..USABLE
            }),
            Some((reason::NO_RECORD_EXTENSION, NO_RECORD))
        );
    }

    /// Wayland outranks every X11 fact, and for observation it is not the same refusal as for
    /// delivery: XWayland provides RECORD and records only its own clients, so a session that
    /// checked the extension alone would record a desktop that looks empty while the user works.
    #[test]
    fn wayland_withholds_observation_however_complete_the_x11_session_looks() {
        let (code, restriction) = observation_restriction(SessionFacts {
            wayland: true,
            ..USABLE
        })
        .expect("a Wayland session cannot observe global input");
        assert_eq!(code, reason::WAYLAND_RESTRICTED);
        assert!(restriction.contains("listen-only"), "{restriction}");

        // And the wire shape a caller actually receives, which is the half axn/220 exists for: the
        // specific code survives rather than flattening into "unavailable".
        let BackendError::CapabilityReason {
            capability, code, ..
        } = observation_refusal(code, restriction)
        else {
            panic!("a refusal from this seam is always typed")
        };
        assert_eq!(capability, Capability::ObserveGlobalInput);
        assert_eq!(code, reason::WAYLAND_RESTRICTED);
    }

    /// Naming what is under a point needs a display and nothing else. It reads the client's own
    /// `_NET_WM_PID`, not the window manager's client list, so a bare X session can still answer.
    #[test]
    fn a_point_can_be_named_without_a_window_manager_or_xtest() {
        assert_eq!(point_lookup_restriction(USABLE), None);
        assert_eq!(
            point_lookup_restriction(SessionFacts {
                window_manager: false,
                screenshot_windows: false,
                xtest: false,
                ..USABLE
            }),
            None
        );
        assert_eq!(
            point_lookup_restriction(SessionFacts {
                wayland: true,
                ..USABLE
            })
            .map(|(code, _)| code),
            Some(reason::WAYLAND_RESTRICTED)
        );
        assert_eq!(
            point_lookup_restriction(SessionFacts {
                x_display: false,
                ..USABLE
            })
            .map(|(code, _)| code),
            Some(reason::NO_X_DISPLAY)
        );
    }

    /// Every reason this backend publishes has to survive the health document's own classification,
    /// or a session fact arrives at a caller spelled `not-implemented` -- which says the build is
    /// missing the feature rather than that the machine is.
    #[test]
    fn every_session_restriction_classifies_as_the_code_it_is_published_with() {
        let restrictions = [
            observation_restriction(SessionFacts {
                wayland: true,
                ..USABLE
            }),
            observation_restriction(SessionFacts {
                x_display: false,
                ..USABLE
            }),
            observation_restriction(SessionFacts {
                record: false,
                ..USABLE
            }),
            point_lookup_restriction(SessionFacts {
                wayland: true,
                ..USABLE
            }),
        ];
        for (code, restriction) in restrictions.into_iter().flatten() {
            assert_eq!(
                axon_core::classify_health_restriction(restriction),
                code,
                "{restriction:?} is published as {code} but health reads it differently"
            );
        }
    }

    #[test]
    fn reports_wayland_restrictions_explicitly() {
        let unavailable = [
            (
                Capability::Scroll,
                "AT-SPI has no portable delta-scroll operation",
            ),
            (
                Capability::PointerInput,
                "requires compositor authorization",
            ),
        ];
        for (capability, reason) in unavailable {
            assert!(
                matches!(super::capability(capability, reason), BackendError::Capability { capability: c, .. } if c == capability)
            );
        }
    }
}
