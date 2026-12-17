# macOS PID-targeted input acceptance campaign

Measures, per application, whether input posted to it with `CGEventPostToPid` while it is **not**
frontmost is acted on — and separates that from whether the post itself succeeded.

That separation is the whole point. `CGEventPostToPid` returns `void`. It reports nothing, ever, and
an application that examined the event and did nothing is indistinguishable from one that acted on
it, which is indistinguishable from one that never received it. Nothing on the sending side can tell
the three apart. Only the target's own behaviour can.

This campaign is evidence, not product code. It changes nothing in `Sources/` and nothing in the
Swift daemon's delivery ladder, and it does not invoke the daemon at all: it measures the operating
system mechanism directly, so the evidence is independent of the implementation that will consume
it. What consumes it is recorded below under [the AXN-125 consumer contract](#the-axn-125-consumer-contract).

## Why this has to be measured

`docs/platform-spec.md` only permits a backend to classify a mechanism as `pixel` when it is bound to
a verified target, derives its coordinates from resolved geometry, and leaves the frontmost
application and the real pointer unchanged. On macOS exactly one mechanism has that shape — a Core
Graphics event posted to a process rather than to the HID tap — and macOS accepts that post from any
Accessibility-trusted process without ever saying what became of it.

There is no honest runtime alternative. A pre-flight probe that produces no observable effect proves
nothing, and one that produces an effect has already mutated the user's window. Inferring acceptance
from a bundle identifier or from linked frameworks is a guess wearing a probe's clothes. So the fact
is measured once, here, and committed.

This is the macOS counterpart of `scripts/linux-toolkit-acceptance/`, which answered the same
question for `XSendEvent`, and of the window-class allowlist that `axon-win probe pixel-click`
earned on Windows.

## Running it

```sh
scripts/macos-toolkit-acceptance/run                    # the whole matrix
scripts/macos-toolkit-acceptance/run --only safari
scripts/macos-toolkit-acceptance/run --skip-build       # reuse the built probe
scripts/macos-toolkit-acceptance/check                  # validate fixtures, verify RESULTS.md
scripts/macos-toolkit-acceptance/check --write          # regenerate RESULTS.md
cd scripts/macos-toolkit-acceptance && python3 -m unittest discover -s tests
```

### There is no hermetic lane, and there cannot be one

The Linux harness brings up its own Xvfb so that a run means the same thing on a developer's machine
and in CI. macOS has no equivalent. PID-targeted delivery is a property of a real window server with
a logged-in user in front of it, and the permission that gates it is granted to a process by a person
in System Settings. A headless macOS lane would measure a machine on which the answer is trivially
"nothing is delivered", which is not the question.

So this runs on an **interactive bench, serialized**, and while it runs it takes over the pointer and
the foreground. Nobody should be typing on the machine: a stray keystroke lands in whichever fixture
holds the focus and contaminates the trial it lands in. The campaign restores the prior frontmost
application and the prior pointer position on every exit path, including a failed trial.

### Permissions

| permission | needed for | when it is missing |
| --- | --- | --- |
| Accessibility | posting any event at all, and the `AXDocument` readback | every row is `blocked` |
| Automation | not used | — |
| Screen Recording | not used | — |

Accessibility is granted to the *process* that posts, which in practice is the terminal or agent
running the campaign. Without it macOS drops every posted event in silence — which from the sending
side looks exactly like a target declining them, and would otherwise produce a full table of
refusals the campaign never earned. `derive_verdict` checks the permission before anything else and
records `blocked`, and `evidence.py` refuses to let an `accepted` or `refused` row exist in a
campaign that ran without it.

## What is in here

| file | what it is |
| --- | --- |
| `run` | entry point; refuses to run off macOS and warns about missing permission |
| `harness.py` | the coordinator: targets, phases, invariants, cleanup, normalization |
| `evidence.py` | schema validation, integrity rules, and the `RESULTS.md` renderer |
| `check` | validates the committed fixtures and verifies `RESULTS.md` has not drifted |
| `schema.json` | the versioned `macos-acceptance-v1` contract the fixtures are written against |
| `page.html` | the measurement page every web-engine target loads |
| `probe/` | the native macOS probe, a standalone Rust crate |
| `targets/electron/` | the pinned Electron runtime's main script (the runtime is gitignored) |
| `tests/` | hermetic tests: phase order, verdicts, integrity, rendering |
| `results.json` | the normalized fixtures, consumed by the future Rust table |
| `RESULTS.md` | generated from `results.json`; never edited by hand |
| `raw/` | the unnormalized record each run writes, **not committed** (see below) |

### The raw record stays on the bench

Every run writes `raw/<campaign>.jsonl`: one line per trial, holding each phase's full readings —
window stacks, per-phase frontmost and pointer readings, every report each target sent. It runs to
hundreds of kilobytes per campaign, it is read by loading it rather than by reading it, and it is
gitignored. What the repository carries is the normalized rows, which hold every observation a
consumer or a reviewer needs; the raw record exists for diagnosing a run while you still have the
machine that produced it.

Each row names its trial in that record (`raw/<campaign>.jsonl#<target>-<action>`), and each run gets
its own campaign identity down to the second. That is what makes `--only` safe: a partial rerun
adds a new campaign and replaces only the rows it measured, so rows it did not touch keep pointing
at the run that actually measured them. `check` rejects a row whose raw reference names a campaign
other than the one that measured it.

### The probe is standalone on purpose

`probe/` is a Rust crate with an empty `[workspace]` table, which makes it its own workspace root and
keeps it out of `rust/Cargo.toml`. Its bindings are macOS-only — Core Graphics, HIServices, the
Objective-C runtime, AppKit, WebKit — and the product workspace's lockfile is resolved with
`--locked` by lanes that build on Linux and Windows. A macOS-only crate landing in that lockfile
would make those lanes carry a resolution they can never build. It has no dependencies at all, so
re-running the campaign on a fresh bench needs no registry access.

On any platform other than macOS the binary refuses with a sentence before a single binding is
reached, and the bindings themselves are behind `#[cfg(target_os = "macos")]`, so a Linux
`cargo check` of the crate never sees a Core Graphics symbol.

## How a target is measured

Each target and action is one trial, run as ordered phases. The order is the argument: everything
that could invalidate the trial is established *before* the dispatch, so a reviewer does not have to
take the campaign's word that the preconditions held.

| phase | what it does | what it protects |
| --- | --- | --- |
| `identity` | reads the target's pid, bundle identifier, versions, process start time, and window list | that the row names something a backend could recognize at dispatch time |
| `controlBefore` | drives the real pointer or the real keyboard at the same target | that the target and the coordinate are live. A silent control invalidates the trial |
| `background` | raises the decoy application and parks the real cursor clear of everything | that the target is genuinely in the background |
| `ownership` | reads the window stack at the dispatch coordinate | that the target, and not the decoy or anything else, owns that point |
| `dispatch` | posts through `CGEventPostToPid`, recording frontmost and pointer either side | the measurement itself |
| `observe` | reads back what the target says happened, and what the decoy received | target-side mutation, and leakage into the wrong application |
| `controlAfter` | drives the real pointer or keyboard again | that the target was still live and still aimed at |
| `restore` | puts the prior frontmost application and the prior pointer back | the machine the campaign borrowed |

The decoy is an AppKit window of the campaign's own, in its own application bundle, that reports
every event it is handed. It holds the foreground so the target is measurably not frontmost, and it
catches delivery that went somewhere the caller did not ask for — a keystroke that lands in the decoy
is worse than one that lands nowhere, and would be invisible if the decoy were a passive window.

### The controls are what make a refusal mean something

Without them, a silent target is ambiguous between "macOS did not deliver this" and "the campaign
aimed at nothing". This is not hypothetical: the first version of the native fixture reported that
even a real, human-speed pointer click failed to move its checkbox. The cause was that an
`NSButton` switch hit-tests what it draws — the box and its label — and not the rest of its frame,
so a click at the centre of the control's frame landed in empty space beside the label. Every
verdict in that run would have been a statement about the fixture. The control caught it, which is
precisely what a control is for.

### Three outcomes, not two

Where a target can report its own event stream — the AppKit fixture, and any page through its
`isTrusted` listeners — the campaign records **arrival** separately from **action**. That separates
an event that never reached the application from one that reached it and was declined, which the
sending side cannot tell apart and which mean very different things for a future implementation.

### Freshness, and why keyboard is measured on its own

The Linux campaign found that Chromium routes background key events to a window only once a
background click has landed in it: a window that has not been clicked drops every delivered key
event in silence. A keyboard row measured after a click row on the same window records the
post-click state and reads as an acceptance it did not earn.

So a keyboard trial here launches its own target and its foreground control is a *keystroke*, not a
click: the measured keystrokes are the first synthetic input that target ever receives. Click trials
are not fresh by construction — their control clicks the target first, which is what licenses them —
and every row says which it is. `evidence.py` refuses a keyboard `accepted` or `refused` row that
does not come from a fresh trial.

### Verdicts

| verdict | what it means |
| --- | --- |
| `accepted` | the target acted, while a decoy held the foreground and the real pointer did not move |
| `refused` | the post completed and the target did nothing |
| `blocked` | the trial could not establish its own preconditions, so it says nothing about the target |
| `unavailable` | the target software was not present on the bench |

A clean Core Graphics post is only `dispatchAccepted`. It is never `accepted`. Missing permission and
absent software are `blocked` and `unavailable`; neither is ever recorded as a refusal, because
neither is the target's answer.

## What was measured, and what it decided

Measured 2026-08-16 on macOS 26.4 (build 25E246), arm64, on an interactive session with
Accessibility permission granted, against Safari 26.4, Google Chrome 151.0.7922.138, a pinned
Electron 43.4.0 runtime, an AppKit fixture, and a WKWebView embedded in a fixture of its own. Ten
rows, every one of them with both controls acting and every invariant held. See
[`RESULTS.md`](RESULTS.md).

**Every click is refused. Every keystroke is accepted.** Not one target acted on a PID-targeted
click, and every target acted on PID-targeted keystrokes — across three unrelated engines and a
native AppKit control, with the decoy frontmost and the real pointer provably unmoved throughout.

### Ghostty, 2026-11-01 (axn/204)

One keyboard row was added on bgsrv-mac, macOS 26.6 (25G72), on a different machine and a newer
macOS than the ten rows above, which were measured on 26.4. Ghostty 1.4.0 is keyboard-only because
it was added to answer one question, and its readback is a sentinel file: the terminal runs a
script that puts the line discipline in non-canonical mode and appends every byte it receives, so
the measured variant stays exactly `keyDown+keyUp/source=null` of the typed characters. It was
**accepted**, with both controls acting, the decoy frontmost throughout, and the pointer unmoved.
axn/204's field report that pid-targeted keystrokes into Ghostty did nothing came from the Swift
daemon's layout-translated construction, which is a different variant. The harness locates an
application by bundle identifier, because a cask installed without sudo lives in `~/Applications`.

### Chords and the Unicode payload (axn/268)

A chord is a different variant from a keystroke, and one variable inside it decides whether AppKit
acts: whether the key's own events carry the character as an explicit Unicode string. On bgsrv-mac
(macOS 26.6), `cmd+n` posted to TextEdit opened a window without the payload and did nothing with
it, through the HID tap, the session tap, and `CGEventPostToPid` alike. AppKit matches a menu key
equivalent against characters it derives from the key code, and a set string defeats the match.
A shifted chord behaves the same way: with this probe, `cmd+shift+s` (TextEdit's Duplicate) acted
without the payload and did nothing with it, two rounds each. The daemon therefore posts every
stroke that holds Command, Control, or Option without a payload, and keeps it on unmodified and
Shift-only strokes and on text, the measured keystroke variant.

The probe posts the daemon's chord shape, each modifier pressed as a key of its own around the key
and the last event holding nothing, with the payload switchable:

```sh
acceptance-probe foreground-chord --pid <pid> --key n --modifiers cmd --payload without --restore
acceptance-probe post-chord --pid <pid> --key s --modifiers cmd,shift --payload with
```

Its `variant` reads `chord/modifiers=<mods>/payload=<with|without>/source=<source>`. The harness has
no `chord` action yet: a row needs a target-side readback of a key equivalent (a fixture menu item,
a page's `keydown` listener reporting `metaKey`), which no target has today, and a chord row is
measured on the bench like every other.

### Live daemon evidence

`live/axn230/` holds the transcript of the Rust daemon's live acceptance on the signed bench, not a
campaign row: each request and response, with `look` trees condensed. It also holds the two
recorded flows, their replay copies with `deliveryPolicy` added, and the replay results. The entry
labelled `flow1-replay` overlapped the lane's own live loop and is not evidence; its rerun,
`flow1-replay-acceptance`, is.

### One mechanism explains all ten rows

The AppKit fixture reports every event `NSApplication` is handed, which makes the cause visible
rather than inferred:

| posted with `CGEventPostToPid` | arrives as | acted on |
| --- | --- | --- |
| `leftMouseDown` / `leftMouseUp` | window number **0**, location in screen coordinates | no |
| `keyDown` / `keyUp` | the target's real window number | yes |

Posting to a process bypasses the window server's hit testing, so a mouse event delivered this way
carries no window association at all. AppKit routes mouse events by window number, and window zero
is no window: there is no view under the coordinate because there is no coordinate space. Nothing
rejects the click. Nothing ever receives it.

Keyboard is different in kind, not in degree. Key events are routed by the application to its own
key window, which the application resolves for itself without the window server's help, so a
pid-targeted keystroke reaches the focused control exactly as an ordinary one would.

That single fact predicts the whole table, and the table confirms it. WebKit, Chromium and AppKit
draw their content inside one window and hit-test within it, so none of them can act on an event
that names no window — which is why there is no Chromium-versus-WebKit difference here of the kind
Linux found, and why the embedded WKWebView behaves identically to Safari. **The macOS refusal is a
property of the delivery mechanism, not of any toolkit.**

### Safari reproduces the field measurement

`safari-click-2026-08-16` is the axn/195 field row, reproduced against a local deterministic
navigation endpoint: the post completes, the page does not navigate, and the URL does not change,
with the decoy frontmost and the pointer unmoved. What the field measurement recorded as
`dispatchSuccess: true, success: false` is recorded here as `dispatchAccepted` with verdict
`refused`, which is the same observation with the ambiguity removed.

### There is no generic signature to key an entry on

A backend holding a process identifier can read a bundle identifier and `CFBundleShortVersionString`
through `NSRunningApplication`, and that is all. Two things it cannot read:

- **The engine.** Chrome's Info.plist names Chrome, not Chromium. The bare Electron runtime reports
  `com.github.Electron`, and a *packaged* Electron application reports its own identifier with
  nothing marking it as Electron at all — the Electron framework's own version was not readable from
  the bundle in this campaign either. There is no macOS equivalent of the AT-SPI toolkit name that
  Linux keys its entries on.
- **What the window contains.** A native window and an embedded web view are the same window to the
  window server.

So a table keyed on applications could only be keyed on bundle identifiers. Neither half of the
result needs one, because both are properties of the mechanism (see the contract below): no target
accepts a click, and every target accepts a keystroke, for the same window-number reason.

### The keyboard result is the application rung, not a pixel rung

Every target acted on background keystrokes with the foreground and the pointer unchanged. It is
deliberately *not* a pixel rung: `docs/platform-spec.md` requires the pixel rung to be bound to a
verified target window with coordinates derived from resolved geometry, and a pid-targeted keystroke
is bound to an application and carries no coordinate at all. It is a different mechanism that
happens to satisfy the same two invariants, and it has its own rung in the delivery vocabulary,
`application`, between `pixel` and `foreground` (axn/230). The five keyboard rows are that rung's
mechanism evidence.

## Rerun policy

Application and macOS releases invalidate these rows. Commits to this repository do not. Each row
carries its own `remeasureWhen`, and the campaign is re-run and re-dated when one of those happens —
not wired into the pull-request gate, which has no interactive desktop, no granted Accessibility
permission, and no reason to re-answer a question whose answer changes on Apple's schedule rather
than on ours.

The hermetic tests under `tests/` *are* suitable for the gate. They claim nothing about macOS. They
claim that a row cannot say more than it measured, which is the property the future acceptance table
depends on.

## The consumer contract

**Home.** The table lives in `rust/axon-mac/src/background.rs`, and `Router::pointer_ladder` and
`Router::keyboard_ladder` in `rust/axon-mac/src/lib.rs` are its only callers. Its tests hold every
row it cites against `results.json`, so a re-measurement that flips a row breaks the build rather
than leaving the table authorizing input on evidence that no longer says so.

**Pointer is a mechanism-level refusal.** No target accepts a pid-targeted click, and the cause is
the mechanism, so the table has no per-application pointer entries at all: one refusal
(`PID_POINTER_REFUSED`) names the mechanism, cites the five refused click rows and the
`windowNumber 0` observation, and applies to every application. It says that macOS delivers no
window-bound mouse event to a process, because a caller told "Safari declined this" would reasonably
try a different application, and every application refuses for the same reason. Scroll is
mouse-class and travels the same refusal; no pid-targeted wheel row was measured, and one action is
one row. Should a future macOS deliver pid-targeted mouse events with a window association, this
campaign is the thing that would detect it.

**Keyboard is mechanism-level availability, with a measured denylist.** The application rung is
available for any target that resolves to a live process (identity: the bundle identifier, or
`pid:<n>`), because key events are routed by the application to its own key window whatever the
application is. Three things make it unavailable: a keystroke that holds a modifier (modified
keystrokes were not measured; a chord is a different variant), a request that names no application,
and an identity on the denylist. A denylist entry is `{bundle_id, reason, evidence}`, and its
evidence must cite a refused row measured at exactly `keyDown+keyUp/source=null`. **The denylist
ships empty.** A field report against another event construction does not qualify: it measured a
different thing. Entries carry no version, because availability is a property of the mechanism and
a version pin would carry no information about it.

**"Unknown bundle identifier fails closed" applies to pointer tables only**, and on macOS it is moot:
the pointer refusal covers every application, known or not.

**The key is what a backend can read at dispatch time.** Holding a process identifier, `axon-mac`
can read a bundle identifier through `NSRunningApplication`. That is what a denylist entry is keyed
on. It may not be keyed on anything the campaign happened to know because it launched the target
itself.

**Dispatch is not delivery.** A completed `CGEventPostToPid` remains dispatch evidence only. It never
authorizes candidate availability and never authorizes goal success. `success` still requires
readback or a declared `expects` postcondition, exactly as it does on the other two platforms.

**Ladder behaviour.** Under `foregroundPermitted`, the router walks past the refused pixel and
application candidates and preserves both obstacles through `alsoRefused`, which is the AXN-101
contract and the reason the field scenario reaches the foreground transaction. Under
`backgroundOnly`, the measured refusal is what the caller gets, named rather than generic. A
keystroke the application rung can carry takes it under either policy, because the quietest rung
that works is always the one taken.

**One action, one row.** Click evidence authorizes clicks. It does not authorize keyboard, drag,
scroll, or a different delivery variant — including a different event source or a different down/up
construction, which is why every row records the exact variant it measured. A variant nobody
measured is a variant nobody measured.

## Signed Calculator relaunch probe

On the native bench, use a notarized release candidate under private daemon
labels. With Calculator closed, start a fresh private daemon for each trial and
pass its Unix socket path to the probe. From the repository root:

```sh
python3 scripts/macos-toolkit-acceptance/live/calculator-relaunch.py \
  "$AXON_SOCKET" scripts/macos-toolkit-acceptance/live/axn125/calculator-swift-0.3.6.axn \
  --mode replay
```

Run five trials each in `replay` and `invoke` mode. The replay must dispatch all
four recorded presses, show 3, and accept a plain invoke of the first name after
a fresh look. The isolated invoke must show 1. Run `never-looked` on a fresh
daemon as a control after a prior trial has returned Calculator to All Clear.
Do not send setup looks to the control daemon. The probe prints one JSON row
per trial and verifies All Clear before quitting Calculator. Save the rows
alongside the candidate revision and release build identity.
