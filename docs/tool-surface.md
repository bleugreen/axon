# What you can do with Axon

Axon gives your agent a way to understand and operate desktop apps using their accessibility information. You describe the outcome; the agent uses Axon to inspect the app, choose a meaningful target, act, and check what happened.

## Start by looking

Ask your agent to look at an app before acting:

> Look at Safari and tell me what is open.

Axon returns a compact description of windows and controls using roles, labels, values, and stable semantic names. It can include a screenshot when that helps. Text that Axon recognizes as a password, credential, or other sensitive value is redacted in that description, with [known limits](#what-is-not-withheld).

## Act on meaningful targets

You can refer to controls by what they are, not by screen coordinates:

> Click the **Create issue** button in Linear.

> Fill the **Email** field with `ada@example.com`.

> Open Safari to `https://example.com`.

Axon prefers semantic actions supplied by the app, such as pressing a button or setting a field value. Coordinates are an escape hatch for surfaces that do not expose useful accessibility information.

Interactive controls use app-scoped semantic targets such as `{app: "Safari", name: "checkout/submit"}`. Observe the app first to obtain a name before acting.

### Semantic-name lifetime

A complete app observation, with no capture bound or native truncation, supersedes
all previously issued names for that process; only names reissued by it remain
usable. Partial observations refresh emitted names without discarding uncovered
names from the last complete capture while the process entry remains retained.
Explicit `childDepth` bounds (including zero), native capture truncation, and all
child pages are partial. Display `depth` and hiding screenshots, frames, or the
rendered tree do not by themselves make a capture partial.

Each process retains at most 32 **referenced partial capture provenance objects**,
releasing the least recently refreshed first. Superseded evidence with no remaining
name references releases its slot promptly; empty partial captures need no slot.
Partial-only names expire when their supporting provenance is released. The last
complete capture remains protected: if a partial refresh of one of its names
expires, that name falls back to the complete capture's evidence. This bound is
neither elapsed time nor a count of all tool calls.

The daemon retains eight observed process entries by default, evicting the least
recently observed first, including all of that entry's complete and partial
evidence. Every registration, including an empty partial observation, refreshes
process recency. Observing a replacement process also removes evidence for a
different PID of the same app identity when that old process is proven dead; live
siblings and uncertain liveness are not treated as dead. An expired name returns
the existing semantic-name not-found error: observe the app again to obtain a
current name. Retention guarantees neither that the element still exists nor that
live resolution is unique; actions still resolve against fresh evidence in the
selected process. Child paging uses a captured handle only while the backend confirms
it is still retained, otherwise resolving the target afresh in the selected process.
Names issued by a child page for nodes beyond an app capture's native limits remain
pageable only while their issuing capture is active. After an intervening capture
invalidates that page chain, the caller must re-walk the pages; a full-app fallback
that cannot reach the target returns the existing not-found error.

## Keep control of your desktop

Actions run in the background when the operating system and app allow it. Axon does not silently move your pointer, steal focus, use the clipboard, or send global keyboard input. Keystrokes addressed to a named app may still reach it in the background where the platform has a measured way to post input to that one process; that input never touches the shared keyboard.

When an action genuinely requires the app in front, your agent must opt in for that specific step. The permission does not carry into later actions.

## Expect honest results

Axon separates “the operating system accepted the input” from “the intended result happened.” If it cannot verify an outcome, it says so. If a safe delivery path does not exist, it refuses the action instead of guessing.

For tasks with a clear result, ask the agent to wait for it:

> Submit the form, then wait until the confirmation message appears.

## What is not withheld

When your agent looks at an app or waits for it to settle, Axon replaces text it recognizes
as a credential, financial detail, or personal data with a marker such as
`<redacted: auth-credential>`. In 0.5.0 text can still get through in these places:

- `wait_for_value` returns the text that matched and the element's last observed text, with no
  exception for password fields.
- `type` returns the text it read back from the field, with no exception for password fields.
- Screen text is checked against the patterns only, so a password that an app shows on screen is
  returned unless it matches one.
- `windows`, `tabs`, and `navigate` return page titles and URLs.
- Screenshots are not masked. They show whatever is on screen.

Axon withholds the value of any field that the app marks as a password, whatever the field is
called. If an app hides the characters without marking the field, Axon withholds the value only when
the field's name, description, or identifier says what it is, or when the text matches a pattern.

## Script repeatable work

A useful sequence can become a short script against the `axon-cmd` SDK, in Python or TypeScript. You can read it, change it, keep it in version control, and run it again. See [From a program](embedding.md#from-a-program).

> Write what we just did as an `axon-cmd` script called `create_issue.py`.

For platform-specific limits, see [Cross-platform support](cross-platform.md).

## Protocol reference

The tools are declared in Rust, in `rust/axon-tool-surface/src/tools.rs`, and exported as the
versioned `schema/tool-surface-v1.json` artifact. Each platform's daemon binary is its own MCP
facade: it embeds that single ordered contract and lists only the tools its platform serves.
Runtime health remains the authority for whether an advertised operation is currently usable. Run
`scripts/check-tool-surface` to detect generated-artifact drift, or pass `--write` to regenerate it.

The artifact has a second consumer: the client SDKs under `sdk/`, whose per-tool method signatures
are generated from it by `sdk/generate.ts` rather than written by hand. One generator serves every
language — `sdk/generator/schema.ts` holds what the artifact *means*, including which `oneOf`
branches refine an object rather than describing one, and each language contributes only a renderer
beside it. `scripts/check-sdk-ts` and `scripts/check-sdk-python` fail the build when a committed
client no longer matches the artifact, and `scripts/check-tool-surface --write` regenerates the
artifact and both clients together so none of them can drift apart. Consumers reach the surface
through [one of two doors](embedding.md#the-one-client-surface): MCP over stdio, or the daemon
socket the SDKs speak.

### Capture a user-authorized Wayland source

On Linux Wayland, `capture_screen(reauthorize?: false)` captures the WINDOW source selected through the desktop ScreenCast portal. It returns source type and dimensions separately from the encoded PNG and never names an app, process, title, or accessibility tree. `reauthorize: true` ignores the existing restore token and replaces it only after a successful portal Start. App-scoped screenshots remain the responsibility of `look`, which honestly refuses them on Wayland.

### See what an app exposes

`look()` lists running UI apps. No daemon serves the longer list of every process:
`all: true` and `format: "debug"` without an app are refused, and so are
`axon look --details` and `axon look --debug`, which send them.

On macOS the list is every application the system has registered as running,
whether or not it lives in an `.app` bundle, except background-only processes.
It includes accessory applications such as menu-bar extras and the agents that
host permission and system dialogs. A background-only process can still be named
by pid, name, or bundle identifier. A name that matches several applications
resolves to the most prominent one, and is ambiguous only between equals.
`all: true` is refused on this backend.

A macOS application that is running but hung stays listed. `look` at it fails
after about two seconds with `-32000` and
`data: {"kind": "application-not-answering", "processId": N}`; `application not
found` means no running application matches.

`look(app: ...)` captures an accessibility snapshot. MCP returns a compact
agent-facing observation by default; `format: "debug"` returns the raw snapshot.
The MCP observation is the `structuredContent` object itself: `app`, `snapshot`,
`tree`, `note`, `focus`, `screenshot`, `screenshotUnavailable`, `screenText`, redaction,
and warnings are top-level siblings. There is no `structuredContent.snapshot`
wrapper. Screenshot metadata stays at `structuredContent.screenshot`; its base64
bytes travel in a sibling MCP image content item.
The observation tree is a DSL string with app-scoped semantic names, normalized roles, labels,
actions, and explicit truncation markers. Full app observations include a window
screenshot by default; use `screenshot: false` or `--no-screenshot` to omit it.
`look(since:)` change checks and semantic-target child pages remain imageless by
default because they refine an observation the caller already has. Observation images are
lossless PNGs, never upscaled, with their longest edge bounded to 1280 pixels. If a
backend cannot capture the requested image, the accessibility observation still succeeds:
`screenshot` is absent and `screenshotUnavailable` reports a stable code and reason.
`screenText: true` OCRs visible text from the screenshot.

Text-location targets resolve visible text to a point from either source; the
`source` parameter's own description carries the exact fallback rule. The
empirical rule worth knowing before picking one: for rendered web content, prefer
`auto` or `screenshot`. AX text matching can only match text the application
actually exposes through accessibility, and browser web content routinely renders
links whose accessibility nodes carry a correct role and frame but no text in any
attribute. When `source: "ax"` finds nothing it reports how many framed nodes
carried no matchable text. That count is the resolver's own measure and is
deliberately not the observation's `⟨N unreadable nodes⟩` marker: the marker
reports children the observation dropped for any reason, including readable ones
folded into a parent's label, so the two answer different questions and can
disagree in both directions.

A text location never matches text that `look` withholds. Such a request answers that the text is
missing, as it does for text that is not there, so it cannot be used to test a guess at a secret.
Target the element by its semantic name instead, or by another text of its own that `look` shows.
The same rule applies to screen text, which is judged by the patterns alone: a value withheld in
the tree only for what its field or an element around it is called can still be matched on screen,
where `screenText` shows it too.

The `resolution` in an action or `wait_for_value` answer, and the candidates in an
ambiguous-name error, carry the `<redacted: ...>` marker in place of any text that `look`
withholds. Resolving a name still compares the original text.

App observations also report `focus`. `available` includes the focused element's
role and label plus its semantic name when that element belongs to the captured
tree. `none` means the app reported no focused UI element. `inaccessible` means
the `AXFocusedUIElement` query itself failed and includes the Accessibility error;
it is never collapsed into `none`.

Deterministic rule redaction is always on for the accessibility and OCR text in
`look`, `look(since:)`, child pages, and the `wait.snapshot` of `wait_for_stability`.
[Other answers](#what-is-not-withheld) return text as it is. Role rules
and curated patterns redact secure field values, secret-labeled values,
structured identifiers, Luhn-valid cards, and known token shapes as
`<redacted: auth-credential>`, `<redacted: pii-identifier>`, or
`<redacted: financial-data>`. Numeric `AXValue` strings on position controls such
as scroll bars, sliders, and value indicators are excluded from card detection;
their digits describe control state rather than financial data.

A semantic name is never derived from text that `look` withholds. An element is named from
the first of its title, label, value, description and identifier that is shown. When some of
that text is withheld and none of the rest can name it, it is named by its role, such as
`main/axtextfield`. If the name is already in use, the element adds its identifier, its
role or its position in the tree (`main/axtextfield-1`, `main/axtextfield-2`);
elements that had nothing withheld keep their names. A window called something like
"Reset password" withholds the value of everything in it that has no title of its own, so
many of its elements can be named this way.

On macOS an application observation carries the application's menu bars beside its
windows, as `app.menuBars`, whether or not a window is open. They are not windows and
are never counted as one; they are how a caller reaches what only the menu offers, and
how it opens a window again. The first is the menu bar (`AXMenuBar`), whose elements are
named under a `menu` lineage: `menu/file` for a bar item and `menu/file/new` for an item
in its menu. Menu items resolve, page, and `invoke ... AXPress` through the same semantic
names and locators as any other element. Capture walks the menu bar to its menu items
and no deeper: a submenu item such as File > Open Recent reports a depth truncation with
its child count, and paging it with `look(target:)` shows its items. Those submenu items
cannot yet be invoked, because resolution recaptures the menu bar at the same bound and
never sees them ([axn/282](cairn://p/axn/282)). That bound keeps the menu bar to roughly
50 to 365 elements; a whole one is up to 800.

What an observation renders of a menu bar depends on whether the application has a
window. With a window open, a default observation renders each menu bar only to its bar
items (`menu/file`, `menu/edit`, and the status items such as `status/axon`), each
carrying its `childCount`, and `look(target: {app, name: "menu/file"})` pages a menu's
items. Paging a menu-bearing item (a bar item, a status item, or a submenu item) pages
its menu's items directly, so `offset`, `limit`, and `total` count menu items rather than
the single `AXMenu` that holds them.

`format: "debug"` defaults to `tree: false`, which drops every root's children, so a
debug observation shows the bar items of neither bar until `tree: true` is passed.

A menu page issues page-relative names, as every child page does: paging `menu/file`
names its New item `file/new`, not `menu/file/new`. The look-issued `menu/file/new`
remains valid, so the item answers to both names, and both press it. A page does not
reissue `menu/...` names because it is named from its own subtree, without the full
capture's disambiguation, and could give a `menu/...` name to a different item than the
full capture did ([axn/283](cairn://p/axn/283)).

With no window the menu bar is the whole interface and renders in
full. An explicit `depth` sets windows and menu bars alike, in either direction. Rendering
never limits naming: every captured menu item is named and invocable whether or not it
was displayed, because display depth does not make a capture partial (see
[semantic name lifetime](#semantic-name-lifetime)).

The second, when the application owns status items, is its status-item bar
(`AXExtrasMenuBar`). Measured on macOS 26.4, the owning application still exposes its
status items there even though the menu bar draws them from Control Center: each is an
`AXMenuBarItem` with subrole `AXMenuExtra`, an on-screen frame, and `AXPress`. An
NSMenu-backed status item's child is its menu, readable while the menu is closed, so the
bar is captured to the same depth as the menu bar: status item, menu, menu items. Status
items and their menus are named under a `status` lineage of their own: `status/axon` for
Axon Menu's item and `status/axon/quit-axon-menu` for an item in its menu. A status item
usually has no title, so its name comes from its description or help text, and failing
those from the application's name (Amphetamine's image-only item is
`status/amphetamine`). Two unlabelled status items of one application both take its name
and are reported ambiguous. A marked menu item carries `checked: true` in the JSON
observation; the compact CLI text does not show it.

Status-menu items are invoked by name while the menu is closed, so opening a menu is never
required to choose from it. A window-less application such as Axon Menu or Amphetamine
shows its status menu in full by default; beside a window the status item shows with its
`childCount` and is paged with `look(target: {app, name: "status/axon"})`. A
popover-style status item (AlDente, for one) has no menu and no children: pressing it
opens a window instead. Status submenu items are subject to the same gap as application
submenu items ([axn/282](cairn://p/axn/282)).

An application running with no open window still observes successfully, and the
observation says so with `note: "no-windows"`. The note is the authority on windows, and
`app.windows` agrees with it; the menu bars are present either way, and the note is
what tells a caller that File > New is the next step rather than something to infer
from a menu-bar-only tree or a degenerate screenshot height. `note` shares the
vocabulary of the `look(since:)` fallback notes: a stable kebab-case statement about
the response as a whole. The change check (`look(since:)`, `wait_for_stability`)
compares windows only: a menu item's enabled state follows selection and focus, so
counting it would make every action look like a change.

The note states an answer, never a silence. When the window query itself fails — an
application busy enough to time it out — the observation says nothing about windows
rather than reporting zero, so `no-windows` always means the application answered
that it has none.

Only the macOS backend reaches this state today. The Windows backend roots capture
at a matched top-level window and refuses an application that has none, and the Linux
backend roots capture at the AT-SPI application object, which is presented as a single
window whether or not any frame is open.

When every child of a rendered node is filtered out of the observation, the tree says so
with a marker naming what disappeared, such as
`⟨1 unreadable node: group[AXHostingView]⟩`, instead of rendering an empty child list
against a non-zero child count. This is how a caller tells "nothing here" from "nothing
readable here" without dropping to `format: "debug"`.

`look(target: {app, name})` fetches a named node's child page. Use the `offset`
and `limit` fields from the returned continuation to page broad sibling lists.
`direct: true` returns only direct children, and `all: true` includes every
direct child. A child page carries the children as a `children` array of the same
JSON nodes as `app.windows` and `app.menuBars` (named, with display options and
redaction applied), with `total`, `offset`, `limit`, and `nextOffset`, and a `baseIndex`
of 1: the paged node is element 0 of the page and its children are numbered after it in
preorder. A node without a semantic name also carries its page `handle`, because a
display `depth` drops captured descendants that a reader counting from `baseIndex` never
sees, and would shift every later count onto another element; the CLI's compact text
prefers that `handle` to its own count. A child page withholds the text a full look withholds,
including text withheld for what an element, window or menu above the paged node is called, or
because the paged node is inside a password field. What stands above the node is read when the node's name is issued, not when it is paged: if an element
above it is renamed to something like "Recovery code" afterwards, the page can still show text that a new full look
would withhold. Before axn/281 the Rust daemons sent the children as a JSON-encoded `tree`
string, which the CLI rendered as an empty line.
`childDepth: 0` on an app observation retains top-level windows without walking
descendants so callers can page children by semantic name. Narrower captures and
child pages follow the [semantic-name lifetime contract](#semantic-name-lifetime).

A full app observation names its process in `app.processIdentifier` when the backend
knows it. Pass that number back as `app` to keep addressing the same process.

`look(app, since: token)` recaptures the app and compares it with the observation the
token came from. It is macOS only: there every full app observation and every change
check carries a fresh `since` token, while Windows and Linux issue none and refuse the
parameter ([axn/311](cairn://p/axn/311)). The answer carries one of:

- `unchanged: true`;
- `diff`, with `added`, `removed` and `changed` elements, each change giving `name`,
  `field`, `from` and `to`;
- `observation`, the whole app, with `note: "diff-exceeded-threshold"` when more than half
  of the elements differ or `note: "baseline-expired"` when the daemon no longer holds the
  earlier observation.

Every form withholds what a full observation of the same elements withholds. The comparison
itself uses the original text, so a change from one withheld value to another is still
reported, with a `<redacted: ...>` marker as both `from` and `to`.

The comparison covers every element in the app's windows: role, subrole, label, value,
description, identifier, actions, editability, child count and truncation. Frames, focus,
enabled state and menu bars are left out. A baseline taken with `childDepth` holds fewer
elements than a change check without it, and so usually exceeds the threshold. The macOS
daemon has no Accessibility event observer behind this, which is why health reports
`observeChanges` as not implemented there.

`navigate`, `windows`, and `tabs` are the narrow semantic browser layer for
Safari and Google Chrome. They use each application's scripting dictionary when
AX does not model navigation or tabs. Navigation accepts only absolute `http`
and `https` URLs and succeeds only when the browser dictionary reads the
requested URL back from the active tab.

That read-back is taken after the tab settles, not the instant the browser
accepts the event. Setting a tab's URL returns immediately, so an immediate read
still describes the page being navigated away from: the URL has already moved
while the title has not. Axon polls the tab until the reading is backed by
evidence of a finished load, bounded to four seconds, and reports both `settled`
and the `settleEvidence` that backs it. A page still loading when the bound
expires is reported as the intermediate state it is rather than waited on
indefinitely, with evidence `bound`, and `elapsedMs` says how long the settle
took.

The two kinds of evidence are not equally strong, which is why the envelope names
which one a caller got. Chrome publishes `loading` on a tab, so evidence
`loading_flag` is the browser stating the load ended. Safari's tab exposes no
equivalent, and Axon does not inject JavaScript into a page to ask, so the only
available evidence is that the read-back stopped changing: evidence
`stable_readback` means the URL and title held still for a continuous stability
window, the same bar `wait_for_stability` sets with `stableMs`. A single repeat
would prove nothing, because a browser holds a placeholder title (often the
address itself) and an intermediate redirect hop still for many poll intervals.
A placeholder that outlasts the whole window is the honest limit of inference
without a loading signal, and `stable_readback` is the field that says so.

The verdict itself is a URL judgment: a title belongs to a load that may still be
in flight, while the URL is the browser's own answer to what it was asked to
show. Requested and final URLs are compared as addresses rather than as strings,
so the browser's own spelling — a root path written `/`, a lowercased host, an
explicit default port, a bare trailing `?` or `#` — is the success it is. A
different host, path, query, or fragment is a different page, so a redirect reads
as `dictionary_mismatch` with `url` naming where the tab actually landed.

Window and tab IDs are one-call,
index-based references and must be refreshed by enumerating again. Browser
enumeration is authoritative from application scripting; `windows` also reports
an AX title/count cross-check when Accessibility access is available, while
`tabs` explicitly reports that a portable AX tab cross-check is unavailable.
Automation consent is separate from Accessibility consent, and these verbs never
prompt for it: they check the existing grant and refuse immediately without it.
Consent is requested deliberately from the daemon menu's Browser Automation item,
and a permission error names the state Axon observed and the remediation that
matches it. Apple Events are bounded by a 15-second
timeout, and on the Rust macOS daemon a call's events share one budget, so `navigate`
returns within about 24 seconds however slowly a browser answers. Both macOS daemons
serve these verbs with the same answers. These operations never accept script
source.

`wait_for_value(target, contains|equals|matches)` repeatedly resolves an app-scoped
semantic name and reads the unique target's readable state until the predicate holds
or the bounded timeout elapses. A call gives exactly one of the three predicates.
It checks readable text fields including `AXValue`, `AXTitle`, `AXDescription`, identifier, and help, so browser controls
whose user-facing label is exposed as `AXDescription` can be waited on honestly.
Timeouts return `success: false` with elapsed milliseconds and either the last
observed readable state (`predicate_timeout`) or the last missing/ambiguous
locator resolution (`target_unresolved_timeout`). This is a settled-state wait;
`look(since:)` checks the whole app once and does not wait.

`wait_for_stability(app, condition)` polls full app observations rather than a
single element value. The default `stable` condition succeeds after the tree and
focused element remain unchanged for `stableMs` (300 ms by default). `changed`
succeeds when those observable fields differ from the initial observation. Both
conditions use a bounded interval of at least 10 ms, cap the timeout at 60 seconds,
and return the last observation as `wait.snapshot` on success or timeout. It withholds
the text a full `look` withholds, while the comparison uses the original text, so a
change from one withheld value to another still counts. This is the post-navigation
settle primitive; use `wait_for_value` when readiness has a specific semantic
field predicate instead.

### Act without stealing focus

Every mutating action takes a `deliveryPolicy`, and the CLI spells
`foregroundPermitted` as `--foreground`. `backgroundOnly` is the default and
forbids application activation, system-focus changes, movement of the real
pointer, global keyboard input, and the clipboard. `foregroundPermitted` allows
the backend to escalate that one action; it is never daemon state and is never
inherited by a later action.

Every action result carries four stable top-level fields alongside `success`,
`strategy`, and `message`: the `deliveryPolicy` it ran under, the `delivery` rung
that carried it, whether the mechanism accepted it (`dispatchSuccess`), and a
`refusal` when Axon declined to act.

#### Input completion

A `click`, `keyboard`, or wheel `scroll` that posts input returns once its
effect was **observed or bounded**, not the moment its events were posted.
Posting only hands events to the window server; the target consumes them later,
and WebKit applies a select-all a few milliseconds after its keydown. Returning
at the post let the next action race the previous one's effect: a mousedown
overtaking keystrokes still queued for WebContent, or typing landing before a
select-all applied (axn/273).

Before posting, Axon reads the focused element of the target (its identity,
value length, a digest of the value, and its selection) and predicts what the
input will do: a typed burst moves the caret and lengthens the value, a
select-all chord selects the whole value, Tab moves focus or changes the value.
After posting it polls the element until the prediction holds, the state holds
still, or a bound passes, and reports how it ended as `inputSettlement`:

| status | meaning |
| --- | --- |
| `effectObserved` | a read showed the predicted effect |
| `quiescent` | the state held still; `expectationMet` says whether it matched the prediction (an input with no prediction, such as a click, reports `true` once still) |
| `unobservable` | nothing could be read, so only a short floor was waited; a wheel is never read |
| `timedOut` | the state was still changing at the one-second cap, or a read overran it |

A reading changes the state only in a field both readings could read, so an
attribute that fails to read for a moment is never taken for an effect, and reads
that keep failing after a good one end as `unobservable`. The cap is hard: every
read is given only what is left of it.

`inputSettlement` also names the `expectation` it waited for, `elapsedMs`, and
`reads`. It is evidence, never a verdict: no status changes `success`,
`dispatchSuccess`, or a refusal. The wait runs inside the delivery transaction,
before the pointer and the prior application are restored, so keys still queued
for the target cannot land in the application being handed back. The field
contents themselves never leave the daemon. An `AXPress` click is a synchronous
accessibility action, not posted input, and carries no settlement. macOS reads
the focused element through Accessibility; Windows and Linux do not read it yet
and always report `unobservable` after the floor.

The rung names what actually happened, classified by observable side effect
rather than by the API that produced it:

| rung | meaning on macOS |
| --- | --- |
| `semantic` | `AXPress`, `AXValue`, `AXScrollToVisible` — no focus change, no activation |
| `pixel` | not emitted: no macOS mechanism binds pointer input to one window, and keyboard input has no window geometry |
| `application` | `CGEventPostToPid` keystrokes to the named app's process, with the frontmost app proved unchanged afterwards; carries no coordinate |
| `foreground` | Global `CGEvent` on the shared devices, allowed only by explicit opt-in |

Actions climb that ladder in order and stop at the first rung their policy and
the runtime allow. A failed semantic attempt may advance to pixel; under
`backgroundOnly` the ladder ends after pixel and application. An accessibility action the app *refuses*
is a failed action, never a reason to send unrelated global input at the same
coordinates, so `invoke` has one rung only. An action reported as **unsupported**
is not a refusal: the element advertised a mechanism it does not implement, and
nothing was ever asked to decide. `scroll` does not advance in either case: its
delta decides between `AXScrollToVisible` and a wheel before anything is sent, and
an `AXScrollToVisible` that fails is an error.

`foregroundPermitted` **raises the ceiling rather than choosing a rung**. An
action still takes the quietest mechanism that works, so opting in costs nothing
when the background path succeeds. A rung only advances when it can prove it did
not take: `type` reads the value back and can, while a click or keystroke cannot,
so a dispatch those accept is where they stop. Escalating past an accepted but
unverifiable dispatch would deliver the action twice.

Background delivery needs a target it can prove. A handle, locator, or text
location carries the owning process; a point carries one only when its `app` is
named. A bare screen point cannot be bound to a window without guessing, so
under `backgroundOnly` it is refused rather than delivered globally.

On macOS a provable target is still not enough for pointer input. Posting a
mouse or wheel event to a process (`CGEventPostToPid`) bypasses the window
server's hit testing: the event arrives with window number 0 and no window
receives it, in every application measured. That is a property of the
mechanism, not of any application, so there is no per-application list. A macOS
click that is not an accessibility press — a point, a text location, or an
element that advertises no `AXPress`, which covers much rendered web content —
has no background rung and refuses under `backgroundOnly` with
`foregroundNotPermitted`, whose `alsoRefused` names `CGEventPostToPid`. Retrying
that one action with `foregroundPermitted` activates the app, proves it
frontmost, and dispatches once. The macOS daemon of Axon 0.3.6 and earlier did
post these clicks and answered `dispatchSuccess: true` with an unverified
outcome for events that never landed; that result is not part of this
contract.

A point Axon *derived* from an image — a `screenshot` coordinate, or recognized
text on Linux — carries more than an application: it also remembers the window
frame its coordinates were computed against. That provenance is what lets delivery
ask, immediately before dispatch, whether the coordinates still mean what they
meant when they were computed.

The question is about one specific window, not about the application. Such a point
means "this position inside *that* window", so delivery requires the application to
still report a window at the frame the coordinates were measured against, and the
point to still fall inside it. Containment in some other window of the same
application is not a passing answer: an application with several windows can have a
different one covering the old coordinates, and a point that now lands in a window
it was never computed from is precisely a stale coordinate. A mismatch is refused
with the measurement behind it — the resolved point, the frame the coordinates were
computed against, and the target's window bounds now — rather than dispatched into
whatever now occupies those coordinates.

The check runs immediately before a background dispatch, and inside the settle
budget before a foreground one, because an activation that has just been performed
may still be moving the window. Nothing here is a claim about stacking: a window
still exactly where it was, with something drawn on top of it, keeps its
coordinates meaningful for a targeted post. A window whose geometry cannot be read
is not treated as evidence in either direction, since refusing on an unanswered
query would ground a working action on a transient fault. A point the caller
supplied has no provenance to check, and is unaffected.

On macOS the frame check guards `screenshot` points: the window server is asked
for the current bounds of the photographed window itself, by the number capture
recorded with the image.
Recognized text and `window` coordinates are proved only to land over a window of
the named application's process.

On Linux the same rule is enforced through the native window identity rather than
through its geometry: capture reports which window it photographed, and the guard
asks the X server for that window's current rectangle. Recognized text whose
capture could not state its source window is refused rather than validated against
an inferred one — asking which window contains the point today is the guess this
rule exists to remove.

### Screenshot points name their observation

A window that has not moved can still show something else. Content scrolls inside
it, a find bar closes and the editor under it re-scrolls, a list reloads: the frame
check above passes, and the same pixel now depicts a different line. A screenshot
pixel therefore means something only against one particular picture, and a
`screenshot` point has to say which picture that was. It names the observation
whose image it was measured on with `observation`, the `since` token that `look`
returned beside the screenshot:

```json
{"app": "Firefox", "coordinateSpace": "screenshot", "observation": "obs-…", "point": {"x": 640, "y": 360}}
```

`observation` may sit on the point or on the target object around it, with the
same precedence as `app` and `coordinateSpace`. It is required for `screenshot`
coordinates and refused for `screen` and `window` ones, which are not measured on
an image. A `screenshot` point without it is malformed (`-32602`) rather than
converted through whatever screenshot is newest.

A token names an observation only inside the daemon instance that issued it. Each
instance starts its observation numbering at an unpredictable point, so a daemon that
restarts and captures in the same order does not re-issue an old token, and a point
carried across a restart is refused rather than resolved against a newer image. For the
same reason a screenshot point cannot be written into a script and used again: a step
meant to repeat takes a fresh `look` first or acts on a semantic name. Converting the
pixel to a screen point instead would produce exactly the unbound coordinate this
contract exists to prevent.

The daemon keeps each observation it returned for as long as it runs. When a
`look` returns a screenshot, it also records the window server's number for the
photographed window and a content signature of that window. The window is the
one whose accessibility frame agrees with the photographed bounds, and its
signature comes from a complete capture of it alone. The look's own capture serves
when it was taken to the full depth and the window came out complete. Otherwise,
because the caller passed `childDepth` or the application's other windows used
up the shared node budget, the window is captured again on its own, from a fresh
budget and to the full depth. The signature is the window's title plus its whole
subtree: structure, roles, text, values, enabled and editable states, and every
element frame. Focus is left out, because moving focus repaints a ring rather
than the layout, and activating the application to click it can move focus by
itself. A capture that is still cut off by the depth or node limit has no
signature at all. Comparing two partial captures proves only that the parts that
were read did not change, so "nothing to compare" is refused rather than passed.

A screenshot point converts through that observation's own encoded image size and
photographed frame. Before anything is activated, the photographed window must
still be on screen at that frame and hold the point, and a fresh solo capture of
it must have the recorded signature. Both checks run again inside the dispatch
transaction, after activation has settled and immediately before the post,
together with the check that the point is over the named application. Activating
an application can itself scroll or move what it shows, for example an editor
scrolling to its caret.

A failed check refuses the point with `-32003`, whose `data` carries
`code: "stale-point"`, the `observation`, and a `reason`; a refusal inside the
transaction also carries the `foreground` hand-back evidence. Nothing is posted
in either case. The remedy is the same for every reason: call `look` again and
measure on its screenshot, or target a semantic name.

| `reason` | Meaning |
| --- | --- |
| `observation-not-retained` | This daemon issued no observation by that token, or issued it before a restart. |
| `observation-has-no-screenshot` | The observation returned no image, such as a `screenshot: false` look or a `since` change check. |
| `observation-of-another-process` | The token's observation depicts a different process from the one `app` names now, for example after a relaunch. |
| `source-window-unattributed` | The observation's image could not be paired with exactly one accessibility window. |
| `content-unverifiable` | The photographed window could not be captured completely, either when the image was taken or now. |
| `content-changed` | The photographed window's content signature differs, or no accessibility window is at its frame any more. |
| `window-moved` | The photographed window is on screen at a different frame, or no longer holds the point. |
| `window-gone` | The photographed window is no longer on screen: closed, minimized, or hidden. A window list that cannot be read is not counted either way. |

The signature detects what accessibility reports: scrolling (scrolled content
reports its elements at new frames, and virtualized editors and lists also change
which elements exist), reflow, elements appearing or disappearing, changed text,
values, and titles, and a window that moved or resized. It cannot detect what
accessibility does not describe. That includes pixels drawn into a canvas, image,
video, game, remote desktop, or mirrored device that exposes one opaque element,
and elements that report neither a frame nor text. In the other direction, two
kinds of window refuse every screenshot point, and a semantic name is the path
there. One is a window whose accessibility content changes continuously, such as
a ticking timer. The other is a window too large to capture within the depth and
node limits, such as a very long web page. Each screenshot-point action costs two
solo captures of the photographed window: one before activation and one
immediately before the post.

Passing the checks is a statement about the window, not about the pixel: the
window is as it was pictured. A screenshot point is still a coordinate with no
element identity, and it does not identify a caret position. After clicking into a
code editor, look again to confirm the caret line before typing. The window-frame
check and the content check are separate invariants, and neither stands in for
the other.

A refusal is an action result, not a transport error: the request was well
formed and the target resolved, and the daemon declined. It carries a stable
`reason`, the `requiredRung` it would have needed, the responsible `capability`,
a diagnostic `message`, and `alsoRefused`. A refusal is always decided before the mechanism it
names produces any native side effect, so a result whose `delivery` is null
dispatched nothing at all. A result that names a rung *and* carries a refusal ran
that rung and was only declined the escalation above it, and it keeps whatever
dispatch evidence that rung earned. Malformed requests and target-resolution
failures remain JSON-RPC errors.

| reason | meaning |
| --- | --- |
| `foregroundNotPermitted` | Only the foreground rung remained and the action did not opt in; the message says to retry with `foregroundPermitted` |
| `backgroundPixelUnsupported` | No target-bound mechanism could carry the action without global input |
| `targetIdentityUnavailable` | The request named coordinates with no application or window behind them |
| `clipboardForbidden` | A clipboard-backed candidate was offered; Axon never uses the pasteboard |
| `activationNotProved` | Foreground escalation could not prove the target became frontmost, so nothing was posted |
| `noDeliveryCandidate` | The action has no delivery mechanism at all on this backend |

`alsoRefused` lists every other rung the ladder walked past, in ladder order,
each with its own `rung`, `reason`, and `message`. The reported `reason` is the
most actionable one — being told to opt in beats being told about a capability
gap you cannot act on — but it is not the only useful one. A click refused as
`foregroundNotPermitted` whose `alsoRefused` names a raw screen point with no
application behind it is telling you the quiet rung would work from a handle; one
whose entry names a toolkit that does not act on background clicks is telling you
it never will for this target. The array is always present, and empty when the
ladder walked past nothing.

Foreground escalation is transactional. Axon captures the prior frontmost
application, activates the target and proves it is frontmost, and dispatches exactly
one action. It hands the session back when the backend can prove doing so will not
redirect pending input; pre-dispatch exits always restore. The result reports that
evidence under `foreground`: prior app identity, whether the target was already
frontmost, whether activation was proved, whether the prior app was restored, and
whether the real pointer was put back. `activationProved` is null when the action
named no application: there was no target to raise, so nothing was activated and
nothing was proved. That is a different statement from `false`, which means an
activation was attempted and did not take, and from `true`, which means a target
was observed frontmost. If activation cannot be proved, nothing is
posted and the action refuses. Failed or deliberately withheld restoration is
reported independently and does not erase dispatch or verification evidence.

Axon has no clipboard path and will not grow one by accident: the pasteboard is
modelled as a forbidden delivery capability that the planner refuses on sight.

### Interact with a target

Interactive element targets are app-scoped semantic names:

```yaml
target:
  app: Safari
  name: checkout/submit
```

`click` accepts semantic-name targets, point targets, and text locations.
`drag` accepts the same pointer target vocabulary for `from` and `to`, though no
shipping daemon implements it: since 0.4.0 every platform, macOS included,
refuses it with a typed `-32004` capability error. Point
coordinates may explicitly use `screen`, `window`, or `screenshot` coordinate
spaces. `screen` and `window` coordinates are logical macOS points, the same units
used by Accessibility frames and dispatched `CGEvent` locations. `screenshot`
coordinates are pixels in the encoded image returned by `look`, after Retina
capture and any downscaling, and a `screenshot` point names that look's `since`
token as `observation` (see "Screenshot points name their observation" above).
Only the macOS daemon accepts point targets; Linux and Windows refuse them. Each
space converts through a specific window, and
which one is part of the contract: `window` coordinates convert through the
application's frontmost window, while `screenshot` coordinates convert through the
window the image actually depicts, which capture records with the image. Those are
not always the same window, and mapping an image coordinate through a window the
image never showed produces a point that looks plausible and lands nowhere near
the pixel that was named. An image with no recorded source window yields no
recognized text and no screenshot-space conversion, because there is no safe guess
to make. Axon converts screenshot pixels using the encoded
image-to-window ratios independently on each axis; callers must not assume a
fixed 2x scale. For example, the center of a 1280 by 720 encoded image is
`{x: 640, y: 360, coordinateSpace: "screenshot", observation: <since>}` regardless
of the window's logical size, and a pixel outside the image is refused. Legacy point payloads without `coordinateSpace` remain logical
screen points for wire compatibility. Semantic-name-derived pointer events are hit-tested
again immediately before dispatch and fail closed if the intended element moved,
is occluded, or cannot be resolved. Explicit point targets carry no intended
element identity, so they dispatch as unverified coordinates; use an app-scoped
semantic name when fail-closed target validation is required. Raw snapshot handles
and standalone locator objects are invalid public targets, including handles shown
by `look(format: "debug")`.

A text location is delivered by what it resolved to, not by the fact that it was
named as text. A match found in the accessibility tree names a real element, so
`click` presses that element: it takes the semantic rung, proves its own outcome,
and never touches the foreground. A match found by OCR has no element behind it
and is delivered as a coordinate carrying its application and provenance. The
result's `strategy` and `delivery` always name which of the two ran, so a caller
that specifically needs a pixel-level click can see when it did not get one.
`drag` and `scroll` keep coordinate delivery for text locations, since neither can
be expressed as an element press.

Pointer results separate dispatch from goal success. No click can read back what
it achieved, whether it was an accessibility press or posted pointer input: it
reports `dispatchSuccess` with `verification.verified` false and leaves `success`
false. To learn whether it worked, observe the app again: wait
for a specific value with `wait_for_value`, or `look` at the result.

`scroll` does one of two things, and the delta decides which. A nonzero `deltaX` or
`deltaY` moves a viewport; negative `deltaY` scrolls down. A delta of zero on both
axes brings a semantic target into view. `deltaY` defaults to -120, so bringing an
element into view needs an explicit `deltaY: 0`. `dispatch.mechanism` names what ran.

| | nonzero delta | zero delta |
| --- | --- | --- |
| macOS | a pixel wheel burst, at the `foreground` rung only | `AXScrollToVisible` on the named element, at the `semantic` rung |
| Windows | UIA `ScrollPattern.Scroll`, at the `semantic` rung | UIA `ScrollItemPattern.ScrollIntoView`, at the `semantic` rung |
| Linux | not available | not available |

`success` is true only when the movement was read back. Windows reads the scroll
position before and after a delta scroll, reports both under `verification`, and sets
`success` when they differ; a viewport already at its end reports `dispatchSuccess:
true` with `success: false`. Bringing an element into view on Windows, and every
scroll on macOS, reads nothing back, so `success` stays false. Look again to see what
is on screen.

On macOS the wheel is aimed at the target's point: the centre of the visible part of a
semantic element, a point, a text location, or the centre of `app`'s focused window
when there is no target. Surfaces that render their own contents, such as iPhone
Mirroring, remote desktops, games, and canvas views, can therefore be scrolled by
point. Under `backgroundOnly` the wheel refuses, and `alsoRefused` names why each
quieter rung is missing: `AXScrollToVisible` cannot carry a delta, and a wheel event
posted to a process arrives with window number 0 and reaches no window. Under
`foregroundPermitted` Axon activates the application the target names, checks that the
point is still over that application, posts the burst, and then attempts to restore the
pointer and the previous application. Either can fail after the wheel was posted, and the
scroll still reports its dispatch, so check `foreground.pointerRestored` and
`foreground.restored` before relying on where the pointer or focus is. A point that names no application activates nothing and must be
over the frontmost one. A point covered by another application's window is refused as
stale, not scrolled. The result reports `eventPath` with `units: "pixel"` and the steps
actually posted. A delta too small to round to a whole pixel posts nothing, and today
still reports `dispatchSuccess: true` with an empty `eventPath.steps` (axn/308).

A zero delta on macOS sends `AXScrollToVisible` to the named element itself, and the
application decides how far to move. An element that does not support the action
returns an error; there is no wheel fallback. A point, a text location, or an app alone
is invalid with a zero delta.

On Windows `scroll` accepts only a semantic target, for either kind of scroll, and
never needs the foreground. A delta scrolls the element, or its nearest ancestor that
scrolls on every requested axis. When there is none, the call fails with a
`capability-unavailable` error; it does not fall back to a wheel.

`type` fills writable fields by setting `AXValue`; use it when the desired
intent is "make this field contain this value." It reads the value
back, and an exact match is a verified success. `type` has no keystroke
fallback; use `keyboard` for a control whose value cannot be set.

`keyboard` requires exactly one explicit intent: `text` accepts arbitrary text,
while `key` accepts only recognized keys and keystrokes such as `End`, `Return`,
or `cmd+shift+p`. Keyboard event dispatch alone is likewise unverified and does
not set `success` to true. `keyboard` has no semantic rung — there is no element
to mutate, only input to deliver — so background delivery needs `app` to name the
receiving application. Without it the only rung left is foreground, and
`backgroundOnly` refuses.

On macOS, text and unmodified keys aimed at a named app travel
the `application` rung: posted to that app's process without activating it,
under either policy, for any app that resolves to a running process. A chord such
as `cmd+s` was not measured at that rung, so it needs `foregroundPermitted`. Key
codes come from a fixed US-ANSI table, never from the active keyboard layout;
text still arrives in any script because each event also carries its characters.
`Delete` is forward delete there, as on Windows and Linux, and `Backspace` is the
key that deletes to the left.

`invoke` runs a named AX action such as `AXPress` or `AXShowMenu`. It is always
semantic and never escalates. On macOS a result whose action did not simply perform names
what happened in `dispatch.outcome`, and a failed one is an ordinary result with
`success: false` rather than a transport error:

| `dispatch.outcome` | `success` | Meaning |
| --- | --- | --- |
| `menuOpened` | true | Pressing a menu-bar or status item opened its menu, and the application is tracking it modally. Invoke one of its items to choose it, or press Escape with `keyboard` to close it. The press is bounded at about one second rather than waiting out the system default. |
| `elementDisabled` | false | The element was disabled in the fresh capture, so nothing was dispatched (`delivery: null`). |
| `actionUnsupported` | false | The element does not support the action (`kAXErrorActionUnsupported`). |
| `actionNotCompleted` | false | The application did not complete or confirm the action, for example `kAXErrorCannotComplete`; its effect is unknown. `message` names the AX error. |

An action that simply performed carries no `outcome`; its effect is not read back, so
`success` is false. These are not delivery refusals: a refusal means
nothing was attempted, while `actionNotCompleted` may already have had its effect.

### Protocol signatures

#### MCP

```text
capture_screen(reauthorize?)
look(app?, target?, since?, screenshot?, screenText?, tree?, offset?, limit?, direct?, childDepth?, depth?, all?, format?, frames?)
navigate(app, url)
windows(app)
tabs(app, window?)
wait_for_value(target, contains?, equals?, matches?, timeoutMs?, intervalMs?)
wait_for_stability(app, condition?, stableMs?, timeoutMs?, intervalMs?)
permit()
click(target, deliveryPolicy?)
type(target, value, deliveryPolicy?)
keyboard(text?, key?, app?, deliveryPolicy?)
scroll(target?, app?, deltaX?, deltaY?, deliveryPolicy?)
drag(from, to, app?, durationMs?, deliveryPolicy?)
invoke(target, name, deliveryPolicy?)
```

#### CLI

```text
axon permit
axon look [app | target-json] [--since snapshot-id] [--no-screenshot] [--screen-text] [--frames] [--json] [--details] [--debug] [--no-tree] [--offset n] [--limit n] [--depth n]
axon wait_for_value '<target-json>' (--contains text | --equals text | --matches regex) [--timeout-ms n] [--interval-ms n]
axon wait_for_stability <app> [--condition stable|changed] [--stable-ms n] [--timeout-ms n] [--interval-ms n]

axon click [--foreground] <target-json>
axon type [--foreground] <target-json> <value>
axon keyboard [--app app] [--foreground] (--text text | --key keystroke)
axon scroll [--app app] [--target target-json] [--dx n] [--dy n]
axon drag [--app app] [--duration-ms n] [--foreground] <from-json> <to-json>
axon invoke [--foreground] <target-json> <action-name>
```

The command line has one positional slot where `look` has two parameters, so the
shape of the argument selects between them: a bare word is an `app` to observe,
and a JSON object is a `target` whose children are paged. Every other command
that takes a target takes it as JSON, because an element target is the
`{app, name}` object `look` returned and never a bare string.

The same commands work on every platform whose daemon serves the tool. `look`
prints the app list as text, and an observation or a page of children as indented
JSON without the bytes of any image. With `--json` it prints one line: the whole
JSON-RPC answer, or for a page just the page. The other commands always print the
answer on one line, whatever it says. If the daemon answers with an error, `look`
prints only the message, to stderr, and exits 1.

For the commands that print the answer, the exit code says what became of the
request:

| Code | Meaning |
| --- | --- |
| 0 | The action was delivered, the wait succeeded, or the answer reports neither, as for `permit` |
| 1 | The daemon answered with an error, which is printed to stdout, or gave no usable answer, which is explained on stderr |
| 2 | The command was used wrongly |
| 3 | The daemon answered that the action was not delivered (`dispatchSuccess: false`) or that the wait did not succeed (`wait.success: false`) |

**0 does not mean verified.** The exit code reports delivery. An action answered
`dispatchSuccess: true, success: false` exits 0, because `success` is advisory: a
click has no declared postcondition, and what `type` reads back can legitimately
differ from what it typed, as in a field that formats its text or a secure field
whose value is withheld. Read `success`, or look again, to learn what the action
did.

**3 does not always mean that nothing happened.** A refusal, whose `delivery` is
null, dispatched nothing. With any other `delivery` the action may have had some
effect, so read `delivery` and `refusal` before trying again.

`permit` exits 0 even when it answers `accessibility: denied`; `axon doctor` exits 1
when no daemon is running or Accessibility is not granted.
