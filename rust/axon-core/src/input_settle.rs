//! The input completion barrier: how long a posted input is waited on before its action returns.
//!
//! Posting a key or a click only hands events to the window server. The target consumes them in
//! its own time, and some effects are applied later still: WebKit applies a select-all a few
//! milliseconds after the keydown reaches WebContent, and a mousedown posted behind keystrokes that
//! are still queued there can overtake them. An action that returns the moment its events are
//! posted therefore lets the *next* action race the previous one's effect.
//!
//! The barrier closes that race by predicting what the input should do to the focused element
//! (caret position, value length, selection, focus) and polling the element until the prediction
//! holds, the state stops changing, or a bound passes. It never asks a read to "flush" anything:
//! a single accessibility read does not wait for the target (axn/273, trial SL1). What it waits
//! for is an *observed effect*, and every outcome is reported, never promoted to success.
//!
//! The state it reads ([`FocusedInputState`]) never leaves the daemon. Its value is reduced to a
//! length and a digest, so no field text is ever serialized.

use crate::{Clock, Key, KeyboardIntent, Modifier, NamedKey, parse_chord};
use serde::Serialize;

/// What a dispatch posted, as far as the barrier needs to know it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PostedInput<'a> {
    /// Characters typed as a burst.
    Text(&'a str),
    /// One chord, in the spelling [`parse_chord`] accepts.
    Key(&'a str),
    Click,
    Wheel,
}

impl<'a> From<KeyboardIntent<'a>> for PostedInput<'a> {
    fn from(intent: KeyboardIntent<'a>) -> Self {
        match intent {
            KeyboardIntent::Text(text) => Self::Text(text),
            KeyboardIntent::Key(key) => Self::Key(key),
        }
    }
}

impl PostedInput<'_> {
    /// Whether the barrier reads the focused element for this input at all. Scrolling rarely
    /// mutates it, so a wheel is only ever given the floor.
    pub fn reads_focus(&self) -> bool {
        !matches!(self, Self::Wheel)
    }
}

/// Whose focused element the barrier reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FocusScope {
    /// Whatever application holds the foreground.
    Frontmost,
    /// The application with this process identifier.
    Process(i64),
}

/// The focused element as the barrier compares it between reads.
///
/// Every field is optional because platforms and controls expose different subsets: a secure
/// field has a length but no value, and some controls have no selection. Lengths are UTF-16 code
/// units, which is how the accessibility APIs count. `element` is an opaque identity that only has
/// to be stable across reads of one element.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FocusedInputState {
    pub element: Option<u64>,
    pub value_length: Option<usize>,
    pub value_digest: Option<u64>,
    pub selection: Option<(usize, usize)>,
}

/// Two readings disagree about one field only when both of them read it. A field one reading
/// failed to read is unknown there, not different, so a partial read is never mistaken for an
/// effect.
fn read_differently<T: PartialEq>(left: Option<T>, right: Option<T>) -> bool {
    matches!((left, right), (Some(left), Some(right)) if left != right)
}

impl FocusedInputState {
    /// Whether a field both readings read changed between them.
    pub fn differs_from(&self, other: &Self) -> bool {
        read_differently(self.element, other.element)
            || read_differently(self.value_digest, other.value_digest)
            || read_differently(self.value_length, other.value_length)
            || read_differently(self.selection, other.selection)
    }

    /// This reading, with any field it could not read carried over from `older`.
    fn merged_over(self, older: Self) -> Self {
        Self {
            element: self.element.or(older.element),
            value_length: self.value_length.or(older.value_length),
            value_digest: self.value_digest.or(older.value_digest),
            selection: self.selection.or(older.selection),
        }
    }
}

/// What a posted input should do to the focused element, predicted from the state before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Expectation {
    /// The caret collapses at `at` in a value `length` long.
    Caret { at: usize, length: usize },
    /// The value becomes `n` long; the selection is not readable.
    Length(usize),
    /// The whole value, `length` long, becomes selected.
    SelectAll { length: usize },
    /// Focus moves, or the value changes.
    FocusOrValueChange,
    /// No prediction: wait until the state holds still.
    AnyChange,
    /// Never read: the input rarely changes the focused element.
    FloorOnly,
    /// Nothing was readable before the post.
    Unobservable,
}

impl Expectation {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Caret { .. } => "caret",
            Self::Length(_) => "length",
            Self::SelectAll { .. } => "selectAll",
            Self::FocusOrValueChange => "focusOrValueChange",
            Self::AnyChange => "anyChange",
            Self::FloorOnly => "floorOnly",
            Self::Unobservable => "unobservable",
        }
    }

    /// Whether `state` is the predicted effect, given the state before the post.
    fn satisfied_by(&self, state: &FocusedInputState, baseline: &FocusedInputState) -> bool {
        let same_element = baseline.element.is_none() || state.element == baseline.element;
        match *self {
            Self::Caret { at, length } => {
                same_element
                    && state.selection == Some((at, 0))
                    && state.value_length == Some(length)
            }
            Self::Length(length) => same_element && state.value_length == Some(length),
            Self::SelectAll { length } => same_element && state.selection == Some((0, length)),
            Self::FocusOrValueChange => {
                read_differently(state.element, baseline.element)
                    || read_differently(state.value_digest, baseline.value_digest)
                    || read_differently(state.value_length, baseline.value_length)
            }
            Self::AnyChange | Self::FloorOnly | Self::Unobservable => false,
        }
    }
}

/// Predicts what `input` should do, from the focused state read just before it was posted.
///
/// `select_all_modifier` is the platform's select-all modifier: Command on macOS, Control
/// elsewhere. A prediction is made only when the baseline makes it exact; anything else waits for
/// the state to hold still instead.
pub fn expectation(
    input: PostedInput<'_>,
    baseline: Option<&FocusedInputState>,
    select_all_modifier: Modifier,
) -> Expectation {
    if let PostedInput::Wheel = input {
        return Expectation::FloorOnly;
    }
    let Some(baseline) = baseline else {
        return Expectation::Unobservable;
    };
    match input {
        PostedInput::Text(text) => typed(text, baseline),
        PostedInput::Key(spec) => match parse_chord(spec) {
            Ok(chord) => {
                let typing = chord
                    .modifiers
                    .iter()
                    .all(|modifier| *modifier == Modifier::Shift);
                match chord.key {
                    Key::Character(character) if typing => {
                        typed_units(character.len_utf16(), character.is_control(), baseline)
                    }
                    Key::Named(NamedKey::Space) if typing => typed_units(1, false, baseline),
                    Key::Named(NamedKey::Tab) if typing => Expectation::FocusOrValueChange,
                    Key::Character(character)
                        if chord.modifiers == [select_all_modifier]
                            && character.eq_ignore_ascii_case(&'a') =>
                    {
                        select_all(baseline)
                    }
                    _ => Expectation::AnyChange,
                }
            }
            Err(_) => Expectation::AnyChange,
        },
        PostedInput::Click => Expectation::AnyChange,
        PostedInput::Wheel => Expectation::FloorOnly,
    }
}

fn typed(text: &str, baseline: &FocusedInputState) -> Expectation {
    // A control character submits, moves focus, or inserts something the caret arithmetic cannot
    // follow, so a burst containing one has no exact prediction.
    typed_units(
        text.encode_utf16().count(),
        text.is_empty() || text.chars().any(char::is_control),
        baseline,
    )
}

fn typed_units(units: usize, unpredictable: bool, baseline: &FocusedInputState) -> Expectation {
    if unpredictable {
        return Expectation::AnyChange;
    }
    match (baseline.selection, baseline.value_length) {
        (Some((at, selected)), Some(length)) if at + selected <= length => Expectation::Caret {
            at: at + units,
            length: length - selected + units,
        },
        // With no readable selection, only an empty field makes the result exact: a non-empty
        // one may already be wholly selected (a number input after select-all reads that way).
        (None, Some(0)) => Expectation::Length(units),
        _ => Expectation::AnyChange,
    }
}

fn select_all(baseline: &FocusedInputState) -> Expectation {
    match (baseline.selection, baseline.value_length) {
        (Some(selection), Some(length)) if length > 0 && selection != (0, length) => {
            Expectation::SelectAll { length }
        }
        _ => Expectation::AnyChange,
    }
}

/// How the barrier ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum InputSettleStatus {
    /// A read showed the predicted effect.
    EffectObserved,
    /// The state held still: after changing, for the stability window, or without ever changing,
    /// for the no-change window.
    Quiescent,
    /// Nothing could be read, so only the floor was waited.
    Unobservable,
    /// The state was still changing at the hard cap.
    TimedOut,
}

/// What the barrier reports alongside the action's result. Evidence, never a verdict: no status
/// turns a dispatch into a failure.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InputSettlement {
    pub status: InputSettleStatus,
    pub expectation: &'static str,
    pub expectation_met: bool,
    pub elapsed_ms: u64,
    pub reads: u32,
}

/// Polls the focused element after a post until the input's effect is observed or bounded.
///
/// Every bound is wall-clock from the moment the post returned, and includes the reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputSettler {
    pub interval_ms: u64,
    pub floor_ms: u64,
    pub stable_ms: u64,
    pub no_change_ms: u64,
    pub timeout_ms: u64,
}

impl Default for InputSettler {
    fn default() -> Self {
        Self {
            interval_ms: Self::DEFAULT_INTERVAL_MS,
            floor_ms: Self::DEFAULT_FLOOR_MS,
            stable_ms: Self::DEFAULT_STABLE_MS,
            no_change_ms: Self::DEFAULT_NO_CHANGE_MS,
            timeout_ms: Self::DEFAULT_TIMEOUT_MS,
        }
    }
}

impl InputSettler {
    /// Measured on bgsrv-mac (axn/274, Safari 26.6 and an AppKit field): one read of the focused
    /// element's identity, value, length and selection took 0.4 ms on average and 14 ms at worst,
    /// and an effect showed up there 1 to 15 ms after the matching DOM or AppKit event. A 5 ms poll
    /// sees it within one interval without loading the target.
    pub const DEFAULT_INTERVAL_MS: u64 = 5;
    /// The whole wait for a control that exposes nothing to read, and the shortest wait for one
    /// with no prediction. Covers the 1 to 7 ms Safari took to apply a select-all after its
    /// keydown, measured on the same machine.
    pub const DEFAULT_FLOOR_MS: u64 = 40;
    /// How long a changed state must hold still before it counts as settled. Longer than the
    /// 20 ms between characters of a typed burst, so a burst still draining is never mistaken for
    /// one that has finished.
    pub const DEFAULT_STABLE_MS: u64 = 60;
    /// How long a prediction waits for a state that never moves (Tab on a lone control, text into
    /// a full or read-only field). The first observable change after an input arrived at most
    /// 30 ms after the call started, which bounds the onset from the post; 80 ms keeps over 2.5x
    /// that margin.
    pub const DEFAULT_NO_CHANGE_MS: u64 = 80;
    /// The hard cap, reached only by a state still changing. Every read is handed what is left of
    /// it, and a read that comes back past it ends the wait as `timedOut` whatever it saw.
    pub const DEFAULT_TIMEOUT_MS: u64 = 1_000;
    /// The budget of the one read taken before the post, which has no cap of its own to share.
    pub const BASELINE_READ_BUDGET_MS: u64 = 100;

    /// `read` is handed the milliseconds left before the cap and must not take longer.
    pub fn settle(
        &self,
        expectation: Expectation,
        baseline: Option<&FocusedInputState>,
        mut read: impl FnMut(u64) -> Option<FocusedInputState>,
        clock: &dyn Clock,
    ) -> InputSettlement {
        let started = clock.now_ms();
        let report = |status, expectation_met, reads, now: u64| InputSettlement {
            status,
            expectation: expectation.name(),
            expectation_met,
            elapsed_ms: now.saturating_sub(started),
            reads,
        };
        let baseline = match (expectation, baseline) {
            (Expectation::Unobservable | Expectation::FloorOnly, _) | (_, None) => {
                clock.sleep_ms(self.floor_ms);
                return report(InputSettleStatus::Unobservable, false, 0, clock.now_ms());
            }
            (_, Some(baseline)) => *baseline,
        };
        let deadline = started + self.timeout_ms;
        let mut previous = baseline;
        let mut last_change = started;
        let mut changed = false;
        let mut readable = false;
        let mut failing_since = None;
        let mut reads = 0;
        loop {
            let before = clock.now_ms();
            if before >= deadline {
                return report(InputSettleStatus::TimedOut, false, reads, before);
            }
            let state = read(deadline - before);
            reads += 1;
            let now = clock.now_ms();
            let elapsed = now.saturating_sub(started);
            if now > deadline {
                // A reader that overran its budget does not get to end the wait any other way.
                return report(InputSettleStatus::TimedOut, false, reads, now);
            }
            match state {
                // A failed read carries no information about the effect. Reads that never succeed
                // end the wait at the floor; failures that outlast the stability window after a
                // good read mean observability was lost, which is not a state still changing.
                None => {
                    let failing = now.saturating_sub(*failing_since.get_or_insert(now));
                    if (!readable && elapsed >= self.floor_ms)
                        || (readable && failing >= self.stable_ms)
                    {
                        return report(InputSettleStatus::Unobservable, false, reads, now);
                    }
                }
                Some(state) => {
                    readable = true;
                    failing_since = None;
                    if state.differs_from(&previous) {
                        last_change = now;
                    }
                    previous = state.merged_over(previous);
                    changed |= state.differs_from(&baseline);
                    let still_for = now.saturating_sub(last_change);
                    match expectation {
                        Expectation::AnyChange => {
                            // The floor and the stability window run concurrently.
                            if elapsed >= self.floor_ms && still_for >= self.stable_ms {
                                return report(InputSettleStatus::Quiescent, true, reads, now);
                            }
                        }
                        predicted => {
                            if predicted.satisfied_by(&state, &baseline) {
                                return report(InputSettleStatus::EffectObserved, true, reads, now);
                            }
                            if (changed && still_for >= self.stable_ms)
                                || (!changed && elapsed >= self.no_change_ms)
                            {
                                return report(InputSettleStatus::Quiescent, false, reads, now);
                            }
                        }
                    }
                }
            }
            clock.sleep_ms(self.interval_ms.min(deadline.saturating_sub(now)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[derive(Default)]
    struct FakeClock(AtomicU64);
    impl Clock for FakeClock {
        fn now_ms(&self) -> u64 {
            self.0.load(Ordering::SeqCst)
        }
        fn sleep_ms(&self, milliseconds: u64) {
            self.0.fetch_add(milliseconds, Ordering::SeqCst);
        }
    }

    fn state(selection: (usize, usize), length: usize) -> FocusedInputState {
        FocusedInputState {
            element: Some(1),
            value_length: Some(length),
            value_digest: Some(length as u64),
            selection: Some(selection),
        }
    }

    /// Settles `input` against a target whose focused state at time `t` is `at(t)`.
    fn settle(
        input: PostedInput<'_>,
        baseline: Option<FocusedInputState>,
        at: impl Fn(u64) -> Option<FocusedInputState>,
    ) -> InputSettlement {
        let clock = FakeClock::default();
        let expected = expectation(input, baseline.as_ref(), Modifier::Command);
        InputSettler::default().settle(expected, baseline.as_ref(), |_| at(clock.now_ms()), &clock)
    }

    #[test]
    fn an_asynchronous_select_all_is_waited_for_and_no_longer() {
        let before = state((5, 0), 12);
        let settled = settle(PostedInput::Key("cmd+a"), Some(before), |t| {
            Some(if t < 20 { before } else { state((0, 12), 12) })
        });
        assert_eq!(settled.status, InputSettleStatus::EffectObserved);
        assert_eq!(settled.expectation, "selectAll");
        assert!(settled.expectation_met);
        assert_eq!(settled.elapsed_ms, 20);
    }

    #[test]
    fn a_typed_burst_is_waited_on_until_its_last_character_lands() {
        let settled = settle(PostedInput::Text("57000"), Some(state((0, 0), 0)), |t| {
            let typed = (t / 3).min(5) as usize;
            Some(state((typed, 0), typed))
        });
        assert_eq!(settled.status, InputSettleStatus::EffectObserved);
        assert!(
            settled.elapsed_ms >= 15,
            "returned before the burst drained"
        );
    }

    #[test]
    fn an_unmet_prediction_ends_when_the_state_holds_still() {
        // A maxlength=3 field accepts half the burst.
        let settled = settle(PostedInput::Text("123456"), Some(state((0, 0), 0)), |t| {
            Some(if t < 10 {
                state((0, 0), 0)
            } else {
                state((3, 0), 3)
            })
        });
        assert_eq!(settled.status, InputSettleStatus::Quiescent);
        assert!(!settled.expectation_met);
        assert_eq!(settled.elapsed_ms, 10 + InputSettler::DEFAULT_STABLE_MS);
    }

    #[test]
    fn unreadable_state_waits_the_floor() {
        let readable_then_not = settle(PostedInput::Click, Some(state((0, 0), 0)), |_| None);
        assert_eq!(readable_then_not.status, InputSettleStatus::Unobservable);
        assert_eq!(readable_then_not.elapsed_ms, InputSettler::DEFAULT_FLOOR_MS);

        let never_readable = settle(PostedInput::Text("x"), None, |_| unreachable!());
        assert_eq!(never_readable.status, InputSettleStatus::Unobservable);
        assert_eq!(never_readable.expectation, "unobservable");
        assert_eq!(never_readable.reads, 0);
        assert_eq!(never_readable.elapsed_ms, InputSettler::DEFAULT_FLOOR_MS);
    }

    #[test]
    fn a_state_that_never_settles_times_out() {
        let settled = settle(PostedInput::Text("x"), Some(state((0, 0), 0)), |t| {
            Some(FocusedInputState {
                value_digest: Some(t + 1),
                ..state((0, 0), 0)
            })
        });
        assert_eq!(settled.status, InputSettleStatus::TimedOut);
        assert_eq!(settled.elapsed_ms, InputSettler::DEFAULT_TIMEOUT_MS);
    }

    #[test]
    fn a_prediction_on_a_state_that_never_moves_ends_at_the_no_change_bound() {
        let still = state((3, 0), 3);
        for (input, name) in [
            (PostedInput::Key("Tab"), "focusOrValueChange"),
            (PostedInput::Text("more"), "caret"),
            (PostedInput::Key("cmd+a"), "selectAll"),
        ] {
            let settled = settle(input, Some(still), |_| Some(still));
            assert_eq!(settled.expectation, name);
            assert_eq!(settled.status, InputSettleStatus::Quiescent, "{name}");
            assert!(!settled.expectation_met);
            assert_eq!(
                settled.elapsed_ms,
                InputSettler::DEFAULT_NO_CHANGE_MS,
                "{name}"
            );
        }
    }

    #[test]
    fn a_partial_read_is_not_a_focus_or_value_change() {
        let before = state((3, 0), 3);
        let partial = FocusedInputState {
            element: Some(1),
            ..FocusedInputState::default()
        };
        let moved = FocusedInputState {
            element: Some(2),
            ..state((0, 3), 3)
        };
        // The same element with its value unreadable, then readable again, then a real move.
        let settled = settle(PostedInput::Key("Tab"), Some(before), |t| {
            Some(match t {
                0..20 => partial,
                20..40 => before,
                _ => moved,
            })
        });
        assert_eq!(settled.status, InputSettleStatus::EffectObserved);
        assert_eq!(settled.elapsed_ms, 40);
    }

    #[test]
    fn the_cap_holds_against_slow_reads() {
        let settler = InputSettler::default();
        let before = state((0, 0), 0);
        let expected = expectation(PostedInput::Text("x"), Some(&before), Modifier::Command);
        let changing = |t: u64| FocusedInputState {
            value_digest: Some(t),
            ..before
        };

        // A reader that keeps to its budget: the wait ends exactly at the cap.
        let clock = FakeClock::default();
        let kept = settler.settle(
            expected,
            Some(&before),
            |left| {
                clock.sleep_ms(left.min(400));
                (left >= 400).then(|| changing(clock.now_ms()))
            },
            &clock,
        );
        assert_eq!(kept.status, InputSettleStatus::TimedOut);
        assert_eq!(kept.elapsed_ms, InputSettler::DEFAULT_TIMEOUT_MS);

        // A reader that overruns and only then sees the effect cannot report it as observed.
        let clock = FakeClock::default();
        let overran = settler.settle(
            expected,
            Some(&before),
            |_| {
                clock.sleep_ms(400);
                let t = clock.now_ms();
                Some(if t > 1_100 {
                    state((1, 0), 1)
                } else {
                    changing(t)
                })
            },
            &clock,
        );
        assert_eq!(overran.status, InputSettleStatus::TimedOut);
        assert!(!overran.expectation_met);
        // Two 400 ms reads with a 5 ms interval after each, then the read that overran.
        assert_eq!(overran.elapsed_ms, 1_210);
    }

    #[test]
    fn sustained_read_failures_after_a_good_read_are_unobservable() {
        let before = state((0, 0), 0);
        let settled = settle(PostedInput::Text("x"), Some(before), |t| {
            (t == 0).then_some(before)
        });
        assert_eq!(settled.status, InputSettleStatus::Unobservable);
        assert_eq!(settled.elapsed_ms, 5 + InputSettler::DEFAULT_STABLE_MS);
    }

    #[test]
    fn the_floor_and_the_stability_window_overlap() {
        let still = state((0, 0), 0);
        let quiet = settle(PostedInput::Click, Some(still), |_| Some(still));
        assert_eq!(quiet.status, InputSettleStatus::Quiescent);
        assert!(quiet.expectation_met);
        assert_eq!(
            quiet.elapsed_ms,
            InputSettler::DEFAULT_FLOOR_MS.max(InputSettler::DEFAULT_STABLE_MS)
        );

        let focused = state((4, 0), 4);
        let moved = settle(PostedInput::Click, Some(still), |t| {
            Some(if t < 30 { still } else { focused })
        });
        assert_eq!(moved.elapsed_ms, 30 + InputSettler::DEFAULT_STABLE_MS);
    }

    #[test]
    fn a_wheel_is_never_read() {
        let settled = settle(
            PostedInput::Wheel,
            Some(state((0, 0), 0)),
            |_| unreachable!(),
        );
        assert_eq!(settled.status, InputSettleStatus::Unobservable);
        assert_eq!(settled.expectation, "floorOnly");
        assert_eq!(settled.reads, 0);
        assert_eq!(settled.elapsed_ms, InputSettler::DEFAULT_FLOOR_MS);
    }

    #[test]
    fn the_expectation_table() {
        let field = state((2, 3), 12);
        let on = |input, base: Option<FocusedInputState>, modifier| {
            expectation(input, base.as_ref(), modifier)
        };
        let mac = Modifier::Command;
        assert_eq!(
            on(PostedInput::Key("cmd+a"), Some(field), mac),
            Expectation::SelectAll { length: 12 }
        );
        assert_eq!(
            on(PostedInput::Key("ctrl+a"), Some(field), mac),
            Expectation::AnyChange
        );
        assert_eq!(
            on(PostedInput::Key("ctrl+a"), Some(field), Modifier::Control),
            Expectation::SelectAll { length: 12 }
        );
        assert_eq!(
            on(PostedInput::Key("cmd+a"), Some(state((0, 12), 12)), mac),
            Expectation::AnyChange,
            "already all selected"
        );
        let no_selection = FocusedInputState {
            selection: None,
            ..field
        };
        assert_eq!(
            on(PostedInput::Key("cmd+a"), Some(no_selection), mac),
            Expectation::AnyChange
        );
        assert_eq!(
            on(PostedInput::Key("Tab"), Some(field), mac),
            Expectation::FocusOrValueChange
        );
        assert_eq!(
            on(PostedInput::Key("shift+Tab"), Some(field), mac),
            Expectation::FocusOrValueChange
        );
        assert_eq!(
            on(PostedInput::Key("x"), Some(field), mac),
            Expectation::Caret { at: 3, length: 10 }
        );
        assert_eq!(
            on(PostedInput::Text("é😀"), Some(field), mac),
            Expectation::Caret { at: 5, length: 12 },
            "UTF-16: é is one unit, the emoji two"
        );
        assert_eq!(
            on(PostedInput::Key("cmd+shift+z"), Some(field), mac),
            Expectation::AnyChange
        );
        assert_eq!(
            on(PostedInput::Key("no-such-key"), Some(field), mac),
            Expectation::AnyChange
        );
        for text in ["", "line\n", "a\tb"] {
            assert_eq!(
                on(PostedInput::Text(text), Some(field), mac),
                Expectation::AnyChange,
                "{text:?}"
            );
        }
        let empty = FocusedInputState {
            selection: None,
            ..state((0, 0), 0)
        };
        assert_eq!(
            on(PostedInput::Text("abc"), Some(empty), mac),
            Expectation::Length(3)
        );
        assert_eq!(
            on(PostedInput::Text("abc"), Some(no_selection), mac),
            Expectation::AnyChange
        );
        assert_eq!(
            on(PostedInput::Click, Some(field), mac),
            Expectation::AnyChange
        );
        assert_eq!(
            on(PostedInput::Text("abc"), None, mac),
            Expectation::Unobservable
        );
    }

    #[test]
    fn the_settlement_serializes_without_field_contents() {
        let settled = settle(PostedInput::Key("cmd+a"), Some(state((5, 0), 12)), |_| {
            Some(state((0, 12), 12))
        });
        assert_eq!(
            serde_json::to_value(&settled).unwrap(),
            serde_json::json!({"status":"effectObserved","expectation":"selectAll",
                "expectationMet":true,"elapsedMs":0,"reads":1})
        );
    }
}
