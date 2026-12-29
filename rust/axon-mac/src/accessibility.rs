//! Whether this process can use the Accessibility API *right now*.
//!
//! `AXIsProcessTrusted()` answers with a per-process verdict that HIServices resolves once and does
//! not revisit. Measured on bglab-mac (2026-09-03) it is frozen in both directions: a daemon that
//! was trusted at launch keeps reporting trusted after the user revokes the grant, and a daemon
//! that started untrusted keeps reporting untrusted after the user restores it. Only a fresh
//! process is honest.
//!
//! The API's behaviour and the cached verdict disagree, and the cached verdict is the wrong one:
//! in the same measurement, AX reads failed on a process whose cached verdict still said trusted.
//! Behaviour is therefore the source this module asks, and the cached verdict is only the fallback
//! for a status that does not settle the question.
//!
//! Which `AXError` a withdrawn grant produces has not been measured yet — `kAXErrorAPIDisabled` is
//! the documented meaning of "the API is off for this caller", and it is what `classify` keys on,
//! but the live revoke/re-grant run that confirms it is still pending. That is why the ladder
//! below is built to fail safe rather than to be right: every status it does not recognise leaves
//! the pre-existing answer untouched. `axon-mac probe trust` is the harness that closes it.
//! See docs/cross-platform-internals.md.

use std::{
    ffi::{CString, c_char, c_void},
    ptr::null,
    time::{Duration, Instant},
};

type CFTypeRef = *const c_void;
type CFStringRef = *const c_void;
type CFDictionaryRef = *const c_void;
type AXUIElementRef = *const c_void;

const UTF8: u32 = 0x0800_0100;

pub(crate) const AX_ERROR_SUCCESS: i32 = 0;
pub(crate) const AX_ERROR_CANNOT_COMPLETE: i32 = -25204;
pub(crate) const AX_ERROR_ATTRIBUTE_UNSUPPORTED: i32 = -25205;
pub(crate) const AX_ERROR_API_DISABLED: i32 = -25211;
pub(crate) const AX_ERROR_NO_VALUE: i32 = -25212;

/// Seconds the probe will wait for the frontmost application to answer.
///
/// `health` is documented as a probe that stays a truthful liveness signal, and it now runs this
/// call. Without an explicit bound a hung frontmost application would stall it for the AX default.
const PROBE_TIMEOUT_SECONDS: f32 = 0.25;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn AXIsProcessTrustedWithOptions(options: CFDictionaryRef) -> bool;
    fn AXUIElementCreateSystemWide() -> AXUIElementRef;
    fn AXUIElementCreateApplication(pid: i32) -> AXUIElementRef;
    fn AXUIElementCopyAttributeValue(
        element: AXUIElementRef,
        attribute: CFStringRef,
        value: *mut CFTypeRef,
    ) -> i32;
    fn AXUIElementSetMessagingTimeout(element: AXUIElementRef, timeout: f32) -> i32;
}
#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    static kAXTrustedCheckOptionPrompt: CFStringRef;
}

/// `CFDictionaryKeyCallBacks` and `CFDictionaryValueCallBacks`, only ever passed by address.
#[repr(C)]
struct DictionaryCallBacks {
    _opaque: [u8; 0],
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFStringCreateWithCString(
        alloc: *const c_void,
        text: *const c_char,
        encoding: u32,
    ) -> CFStringRef;
    fn CFRelease(value: CFTypeRef);
    fn CFDictionaryCreate(
        alloc: *const c_void,
        keys: *const CFTypeRef,
        values: *const CFTypeRef,
        count: isize,
        key_callbacks: *const DictionaryCallBacks,
        value_callbacks: *const DictionaryCallBacks,
    ) -> CFDictionaryRef;
    static kCFBooleanTrue: CFTypeRef;
    static kCFTypeDictionaryKeyCallBacks: DictionaryCallBacks;
    static kCFTypeDictionaryValueCallBacks: DictionaryCallBacks;
}

struct Owned(CFTypeRef);
impl Drop for Owned {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) }
        }
    }
}

/// What an Accessibility call just said about this process's access.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AxAccess {
    /// The call was served, so the API is on for this process.
    Granted,
    /// The API answered `kAXErrorAPIDisabled`, so it is off for this process.
    Denied,
    /// The status does not distinguish an unresponsive target from a denial.
    Unknown,
}

impl AxAccess {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Granted => "granted",
            Self::Denied => "denied",
            Self::Unknown => "unknown",
        }
    }
}

/// What an `AXError` says about access, erring toward leaving today's answer in place.
///
/// `kAXErrorNoValue` and `kAXErrorAttributeUnsupported` mean the call was *served* — a session with
/// nothing focused must not read as denied. `kAXErrorCannotComplete` is ambiguous between an
/// unresponsive target and a denial, so it defers to the cached verdict rather than flipping it.
/// Only `kAXErrorAPIDisabled` makes a trusted-looking process denied, which is why this ladder is
/// safe to run ahead of the live measurement: in the granted case it can only answer `Granted` or
/// `Unknown`, and both preserve the pre-existing behaviour.
pub(crate) fn classify(status: i32) -> AxAccess {
    match status {
        AX_ERROR_SUCCESS | AX_ERROR_NO_VALUE | AX_ERROR_ATTRIBUTE_UNSUPPORTED => AxAccess::Granted,
        AX_ERROR_API_DISABLED => AxAccess::Denied,
        _ => AxAccess::Unknown,
    }
}

fn cfstring(value: &str) -> Option<Owned> {
    let text = CString::new(value).ok()?;
    let value = unsafe { CFStringCreateWithCString(null(), text.as_ptr(), UTF8) };
    (!value.is_null()).then(|| Owned(value))
}

/// The raw `AXError` from reading an attribute off an element, releasing anything it hands back.
fn read_status(element: AXUIElementRef, attribute: &str, timeout_seconds: f32) -> i32 {
    let Some(attribute) = cfstring(attribute) else {
        return AX_ERROR_CANNOT_COMPLETE;
    };
    if element.is_null() {
        return AX_ERROR_CANNOT_COMPLETE;
    }
    let element = Owned(element);
    unsafe { AXUIElementSetMessagingTimeout(element.0, timeout_seconds) };
    let mut value = null();
    let status = unsafe { AXUIElementCopyAttributeValue(element.0, attribute.0, &mut value) };
    drop((!value.is_null()).then(|| Owned(value)));
    status
}

/// The raw `AXError` from asking the system-wide element for the focused application.
pub(crate) fn system_wide_status() -> i32 {
    read_status(
        unsafe { AXUIElementCreateSystemWide() },
        "AXFocusedApplication",
        PROBE_TIMEOUT_SECONDS,
    )
}

/// The raw `AXError` from the `AXTitle` read that settles an inconclusive system-wide probe.
pub(crate) fn application_title_status(pid: i32, timeout_seconds: f32) -> i32 {
    read_status(
        unsafe { AXUIElementCreateApplication(pid) },
        "AXTitle",
        timeout_seconds,
    )
}

/// How long [`access`] may spend asking applications, all of them together.
const APPLICATION_SWEEP_BUDGET: Duration = Duration::from_millis(500);

/// Whether the API is on for this process, asking `applications` when the system-wide probe cannot
/// say.
///
/// The system-wide read answers `kAXErrorCannotComplete` whenever no application has focus, with or
/// without the grant, while a read of any responsive application is conclusive. `applications` is
/// asked in order, so it should lead with those likeliest to answer.
pub(crate) fn access(applications: impl IntoIterator<Item = i32>) -> AxAccess {
    match probe() {
        AxAccess::Unknown => {
            let started = Instant::now();
            first_conclusive(
                applications,
                || started.elapsed(),
                |pid, timeout| classify(application_title_status(pid, timeout.as_secs_f32())),
            )
        }
        settled => settled,
    }
}

/// The first conclusive verdict from `read`, within [`APPLICATION_SWEEP_BUDGET`].
///
/// One is enough: a single served call proves the API is on for this process, and a single
/// `kAXErrorAPIDisabled` proves it is off.
fn first_conclusive(
    applications: impl IntoIterator<Item = i32>,
    elapsed: impl Fn() -> Duration,
    mut read: impl FnMut(i32, Duration) -> AxAccess,
) -> AxAccess {
    for pid in applications {
        let left = APPLICATION_SWEEP_BUDGET.saturating_sub(elapsed());
        // A zero timeout would mean the system default rather than none.
        if left.is_zero() {
            break;
        }
        let verdict = read(
            pid,
            left.min(Duration::from_secs_f32(PROBE_TIMEOUT_SECONDS)),
        );
        if verdict != AxAccess::Unknown {
            return verdict;
        }
    }
    AxAccess::Unknown
}

/// Ask the Accessibility API to do a trivial piece of work and classify what it says.
pub(crate) fn probe() -> AxAccess {
    classify(system_wide_status())
}

/// The one answer the backend acts on: behaviour first, the cached verdict only when behaviour is
/// inconclusive.
pub(crate) fn granted() -> bool {
    match probe() {
        AxAccess::Granted => true,
        AxAccess::Denied => false,
        AxAccess::Unknown => cached_trust(),
    }
}

/// `AXIsProcessTrusted()` — the verdict resolved at process start.
pub(crate) fn cached_trust() -> bool {
    unsafe { AXIsProcessTrusted() }
}

/// `AXIsProcessTrustedWithOptions(NULL)` — the candidate cheap live check, measured by the probe.
pub(crate) fn trust_with_options() -> bool {
    unsafe { AXIsProcessTrustedWithOptions(null()) }
}

/// `AXIsProcessTrustedWithOptions({kAXTrustedCheckOptionPrompt: true})`: asks macOS to show the
/// Accessibility prompt for this process. macOS shows it only while the grant is undecided.
fn request_trust_prompt() -> bool {
    unsafe {
        let keys = [kAXTrustedCheckOptionPrompt];
        let values = [kCFBooleanTrue];
        let options = Owned(CFDictionaryCreate(
            null(),
            keys.as_ptr(),
            values.as_ptr(),
            1,
            &raw const kCFTypeDictionaryKeyCallBacks,
            &raw const kCFTypeDictionaryValueCallBacks,
        ));
        AXIsProcessTrustedWithOptions(options.0)
    }
}

/// `permit`: request the Accessibility prompt, then report trust the way `health` does.
pub(crate) fn permit() -> axon_core::PermitResult {
    permit_with(request_trust_prompt, granted)
}

/// The prompt call returns the per-process verdict, which is resolved once at launch and frozen
/// (see the module notes), so it is discarded. The answer comes from the same behavioural check
/// `health` publishes, asked after the prompt, so `permit` and `health` cannot disagree.
fn permit_with(
    prompt: impl FnOnce() -> bool,
    granted: impl FnOnce() -> bool,
) -> axon_core::PermitResult {
    let _frozen_verdict = prompt();
    axon_core::PermitResult {
        accessibility: if granted() {
            axon_core::AccessibilityTrust::Trusted
        } else {
            axon_core::AccessibilityTrust::Denied
        },
        prompted: true,
    }
}

/// One sample of every trust signal side by side, so a revoke/re-grant toggle separates "the
/// verdict is cached" from "the API is disabled" without any inference.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TrustObservation {
    pub ax_is_process_trusted: bool,
    pub ax_is_process_trusted_with_options: bool,
    pub system_wide_status: i32,
    pub pid: Option<i32>,
    pub pid_status: Option<i32>,
    pub derived: &'static str,
    pub granted: bool,
}

pub(crate) fn observe(pid: Option<i32>) -> TrustObservation {
    let system_wide_status = system_wide_status();
    let derived = classify(system_wide_status);
    let cached = cached_trust();
    TrustObservation {
        ax_is_process_trusted: cached,
        ax_is_process_trusted_with_options: trust_with_options(),
        system_wide_status,
        pid,
        pid_status: pid.map(|pid| application_title_status(pid, PROBE_TIMEOUT_SECONDS)),
        derived: derived.name(),
        granted: match derived {
            AxAccess::Granted => true,
            AxAccess::Denied => false,
            AxAccess::Unknown => cached,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The safety argument for the whole design, so this one is exhaustive over the statuses that
    /// carry meaning: only `kAXErrorAPIDisabled` may flip a trusted-looking process to denied.
    #[test]
    fn classify_maps_every_meaningful_status() {
        for (status, expected) in [
            (AX_ERROR_SUCCESS, AxAccess::Granted),
            (AX_ERROR_NO_VALUE, AxAccess::Granted),
            (AX_ERROR_ATTRIBUTE_UNSUPPORTED, AxAccess::Granted),
            (AX_ERROR_API_DISABLED, AxAccess::Denied),
            (AX_ERROR_CANNOT_COMPLETE, AxAccess::Unknown),
            (-25202, AxAccess::Unknown),
            (-1, AxAccess::Unknown),
        ] {
            assert_eq!(classify(status), expected, "AXError {status}");
        }
    }

    #[test]
    fn the_sweep_passes_silent_applications_and_stops_at_the_first_conclusive_one() {
        for verdict in [AxAccess::Denied, AxAccess::Granted] {
            let mut asked = Vec::new();
            let settled = first_conclusive(
                [1, 2, 3],
                || Duration::ZERO,
                |pid, _| {
                    asked.push(pid);
                    if pid == 1 { AxAccess::Unknown } else { verdict }
                },
            );
            assert_eq!(settled, verdict);
            assert_eq!(asked, [1, 2]);
        }
    }

    /// Every application is hung: each read spends the whole timeout it is given.
    #[test]
    fn hung_applications_cannot_spend_more_than_the_sweep_budget() {
        let spent = std::cell::Cell::new(Duration::from_millis(100));
        let settled = first_conclusive(
            1..=1000,
            || spent.get(),
            |_, timeout| {
                assert!(!timeout.is_zero());
                spent.set(spent.get() + timeout);
                AxAccess::Unknown
            },
        );
        assert_eq!(settled, AxAccess::Unknown);
        assert_eq!(spent.get(), APPLICATION_SWEEP_BUDGET);
    }

    /// `permit` answers from the behavioural check, never from the prompt call's frozen verdict,
    /// and asks it only after the prompt.
    #[test]
    fn permit_reports_the_health_answer_after_prompting() {
        use axon_core::AccessibilityTrust::{Denied, Trusted};
        for (frozen, behaviour, expected) in [
            (false, true, Trusted),
            (true, false, Denied),
            (true, true, Trusted),
            (false, false, Denied),
        ] {
            let order = std::cell::RefCell::new(Vec::new());
            let result = permit_with(
                || {
                    order.borrow_mut().push("prompt");
                    frozen
                },
                || {
                    order.borrow_mut().push("granted");
                    behaviour
                },
            );
            assert_eq!(result.accessibility, expected);
            assert!(result.prompted);
            assert_eq!(*order.borrow(), ["prompt", "granted"]);
        }
    }

    /// Manual: run from a terminal whose responsible process lacks the Accessibility grant.
    ///
    /// `cargo test -p axon-mac -- --ignored probe_reports_denied_without_accessibility_trust`
    /// Left out of the CI gate because it asserts on host TCC state the build slot cannot set. The
    /// first assertion guards the premise: run inside a trusted process this measures nothing, and
    /// saying so is more useful than a verdict mismatch.
    #[test]
    #[ignore = "asserts on host Accessibility TCC state"]
    fn probe_reports_denied_without_accessibility_trust() {
        assert!(
            !cached_trust(),
            "this process holds the Accessibility grant, so it cannot measure a denial; run the \
             test from a terminal whose responsible process is not in the Accessibility list"
        );
        let applications = crate::workspace::registered_applications();
        assert_eq!(
            access(applications.iter().rev().map(|app| app.process_id)),
            AxAccess::Denied,
            "system-wide status {}",
            system_wide_status()
        );
        assert!(!granted());
    }
}
