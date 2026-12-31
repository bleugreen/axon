# Embedding Axon

This guide is for developers building on Axon: products that bundle and manage the service as part of their own experience.

This is the contract a consumer relies on when it bundles Axon with something else: one facade,
one set of lifecycle verbs, and one machine-readable status document across supported platforms.

Axon's trust boundary is deliberately local and does not move. There is no remote protocol, no
network listener, and no authentication layer, and there never will be. A consumer that needs to
reach Axon across a machine boundary supplies its own transport and its own authorization; Axon
only ever speaks to the same user on the same machine.

## Pin a version

A release is one product version built natively for three targets and published together. Pin an
exact version and upgrade deliberately; nothing in the contract resolves a mutable "latest".

| Target | Artifact | Contains |
| --- | --- | --- |
| macos/aarch64 | `Axon-<version>-macos-aarch64.zip` | a signed `Axon.app` at the archive root: the daemon as its main executable, the nested `Axon Menu.app`, and the bundled `axon` CLI |
| windows/x86_64 | `axon-win-<version>-windows-x86_64.zip` | Authenticode-signed `axon-win.exe` |
| linux/x86_64 | `axon-linux-<version>-linux-x86_64.tar.gz` | `axon-linux` and its systemd user unit template |

Every archive ships a `.sha256` sibling. The publishing job refuses to create a release unless all
three archives and all three checksums are present, and it re-verifies the checksums against the
bytes that reach the release rather than trusting the job that produced them.

## Signed release binaries

The macOS and Windows artifacts carry a publisher identity: a Developer ID signature plus an Apple
notarization ticket on macOS, and an Authenticode signature on `axon-win.exe`. Linux has no
equivalent desktop trust check, so the `.sha256` sibling is the whole story there.

On Windows this is a functional requirement rather than a nicety. Axon's daemon does what malware
does structurally — it registers a scheduled task, relaunches itself into the interactive session,
and serves a named pipe — so an unsigned build is judged on behavior alone. Two things follow from
that, both measured on the project's Windows lab machine. Defender's block-at-first-sight holds the
first execution of a binary it has never seen while it waits on a cloud verdict, which delayed a
fresh unsigned `axon-win.exe` by about 47 seconds before its first instruction ran; a signature
turns each build into another artifact from a publisher already known rather than a new unknown
file. And Defender's machine-learning behavioral detections quarantined an unsigned build outright
mid-run, which is the same judgement reached with more consequence. A consumer installing an
unsigned build hits both.

What this means for a consumer: verify the checksum for integrity, and verify the signature for
provenance. On Windows, `Get-AuthenticodeSignature` on the extracted `axon-win.exe` reports `Valid`
and names the publisher. The signature is timestamped, so it stays valid after the signing
certificate itself expires. The release workflow verifies this from inside the published archive
before uploading it, because that is the file a consumer actually downloads.

Windows signing begins with the first release the signing-enabled pipeline builds; releases
published before the signing certificate was provisioned carry a valid checksum and no signature.
Checking a given version is the same one-line command either way, so a consumer never has to guess
which side of that line a pin falls on.

Signing is not a substitute for the checksum. The checksum says the bytes are the bytes that were
published; the signature says who published them and that Windows should treat them accordingly.

The repository-root `VERSION` file is the release source. The Swift and Rust literals are derived
copies, `scripts/check-version` fails the build when they drift, and a release tag that disagrees
with `VERSION` is rejected rather than producing artifacts named after something else. The same
version appears in `status --json`, in `version`, and in the MCP `serverInfo`, so a consumer can
confirm that the binary it installed is the one that is running.

## The one client surface

There is one tool surface, defined once in `rust/axon-tool-surface` and exported as
`schema/tool-surface-v1.json`. It is reached two ways, and both are covered by compatibility
expectations: an agent host speaks MCP over stdio, and a program speaks JSON-RPC to the daemon
socket. Neither is a second implementation — they are two doors into the same daemon.

### From an agent host

`<axon binary> mcp` over stdio is the canonical way to drive Axon from an agent host.

```sh
axon mcp                                           # macOS
"$HOME/.local/lib/axon/current/axon-linux" mcp     # Linux
```

```powershell
& (Join-Path $env:LOCALAPPDATA 'Axon\current\axon.exe') mcp  # Windows
```

The facade is a short-lived process that forwards to the long-lived daemon over local IPC. It is
not a second implementation of the tool surface; if the daemon is not running, the facade reports
the failure rather than answering on its own.

### From a program

A program should not spawn a stdio facade to make one call. It talks to the daemon socket directly,
and the recommended clients for that are published under one name, `axon-cmd`, on both npm and
PyPI. They are built from `sdk/ts` and `sdk/python`, and their per-tool methods are generated from
`schema/tool-surface-v1.json` by one generator rather than maintained by hand, so neither can
describe a tool surface the other does not.

```sh
npm install axon-cmd      # or: bun add axon-cmd
```

```sh
uv add axon-cmd           # or: pip install axon-cmd
```

Both packages have zero runtime dependencies and are versioned with the daemon, so `axon-cmd 0.5.0`
is the client for Axon 0.5.0. Neither package installs or contains the daemon: Axon is a separate
install (see [Install Axon](install.md)) and has to be running, which is exactly what
`Axon.connect()` confirms before it returns. The Python import name is `axon_cmd`, which is not the
`axon` distribution on PyPI — that name belongs to an unrelated project.

```ts
import { Axon } from "axon-cmd";

const axon = await Axon.connect();
const app = axon.app("Safari");

await app.look();
await app.click("checkout/submit");
await app.waitForValue("status", { contains: "Done" });
console.log(await app.changedSince());      // macOS only
```

```python
from axon_cmd import Axon

axon = Axon.connect()
app = axon.app("Safari")

app.look()
app.click("checkout/submit")
app.wait_for_value("status", contains="Done")
print(app.changed_since())                  # macOS only
```

A script like this is how a workflow repeats. It can branch, retry, and be reviewed like any other
code, and the daemon stores none of it.

The Python client is synchronous: every call is one blocking round trip, which an asyncio program
wraps in `asyncio.to_thread`.

The protocol underneath is deliberately small, and a consumer who wants another language can
implement it in an afternoon: connect, write one newline-terminated JSON-RPC request, read one
newline-terminated response, close. **One connection carries exactly one call.** The endpoint is
the same local IPC the CLI uses — `AXON_SOCKET_PATH` or `/tmp/axon.sock` on macOS,
`$XDG_RUNTIME_DIR/axon-v1.sock` on Linux, and the `axon-v1` named pipe on Windows.

Two properties of the socket are worth knowing before writing against it. A JSON-RPC `error` means
the request never reached its tool, while a refusal arrives as an ordinary successful response
carrying `refusal` — a client that throws on refusals is reporting a policy decision as a
malfunction. And `look` over the socket returns the raw structured snapshot with daemon-derived
semantic names, not the compact observation the MCP facade and the CLI render; the DSL is a
presentation the daemon owns, and a client that reimplemented it would be a second implementation
of exactly the thing this section rules out.

Everything else in this document is lifecycle and status. Those use local CLI-to-daemon IPC only:
a mode-0600 Unix socket on macOS and Linux, and a DACL'd named pipe restricted to the current
user's SID on Windows.

## Lifecycle verbs

Four verbs mean the same thing on every platform, each implemented with that platform's native
mechanism.

| Verb | Effect |
| --- | --- |
| `daemon install` | Register this install's daemon to start at login, then wait for the daemon to answer a health request |
| `daemon uninstall` | Stop the daemon and remove the registration |
| `daemon restart` | Restart the daemon that is already registered, without changing the registration |
| `shutdown` | Stop the running daemon, leaving the registration in place |

`daemon install` is the only verb that writes a registration. **`daemon restart` never re-registers**:
it restarts whatever is installed, regardless of which binary invokes it, and fails with exit 1
directing the caller to `daemon install` when nothing is registered. This matters because the
alternative reintroduces the failure the permanent-path rule exists to prevent — an agent that
restarts from a temporary build directory would silently repoint a working installation at a path
about to disappear.

Install and uninstall are idempotent: installing over an existing registration rewrites it, and
uninstalling an absent registration succeeds. A consumer can run `daemon install` on every deploy
without checking first.

### Two jobs on macOS

On macOS an install is two launchd jobs managed as one unit by the CLI
(`rust/axon-cli/src/macos/supervision.rs`):
the daemon, and the menu bar app that presents it. They are separate jobs so that each is its own
responsible process and neither inherits the other's privacy attribution, and every verb acts on
both.

| Label | Program | Environment | KeepAlive |
| --- | --- | --- | --- |
| `dev.axon.daemon` | `Axon.app/Contents/MacOS/Axon`, no arguments | `AXON_SOCKET_PATH`, `AXON_DAEMON_MANAGED_BY_LAUNCHD=1` | always |
| `dev.axon.menu` | `Axon.app/Contents/Library/Applications/Axon Menu.app/Contents/MacOS/AxonMenu` | `AXON_SOCKET_PATH` | only after a crash |

`daemon install` is a transaction. It checks that both executables exist, snapshots whatever plists
are already there, writes both, stops the menu and then the daemon, starts the daemon, waits for a
health answer from the program it just registered, and only then starts the menu, so the menu never
comes up against the daemon being replaced. Any failure puts the previous plists back and reloads
whatever was loaded before, so a failed install leaves the old registration working rather than
half-replaced. After a successful install it deletes the retired 1Password index file (see
[Redaction](#redaction)). An install that is Axon's own, at `~/Applications/Axon.app` or in a version
folder under `~/.local/lib/axon`, then moves `~/.local/bin/axon` out of those folders and removes the
ones nothing uses. An install anywhere else leaves both alone.

`daemon restart` bounces each job whose plist exists and rewrites neither. A registration written
by a release that had no menu job has only the daemon's plist, and restarting it restarts the
daemon alone; restart never adds a job, because that would make whichever CLI asked the registered
one. `shutdown` stops both jobs, menu first, and leaves both plists in place. `daemon uninstall`
stops and removes both.

The menu's `KeepAlive` is the one deliberate asymmetry. **Quit Axon Menu** exits 0 and launchd
leaves the menu stopped, because quitting a menu is a person's decision; a crash exits non-zero and
launchd brings it back. Quitting the menu never stops the daemon, and nothing in the menu does:
the daemon's exit is always a failure for launchd to recover from, and `shutdown` is the control
that stops it.

`shutdown` is idempotent only when nothing is listening. A daemon that accepts a connection and
then fails to answer, or a platform stop command that fails, is reported as an operational failure
rather than success; the command confirms the endpoint is gone before claiming it stopped
anything. Reporting a stop that did not happen would leave a process holding the endpoint while
whoever asked believes the machine is clear.

Registration is platform-native:

| Platform | Mechanism | Where |
| --- | --- | --- |
| macOS | Two LaunchAgents | `dev.axon.daemon` and `dev.axon.menu` at `~/Library/LaunchAgents/<label>.plist`, `LimitLoadToSessionType=Aqua` |
| Windows | Scheduled task | `Axon Windows Daemon`, `ONLOGON`, restricted to the current interactive user |
| Linux | systemd user unit | `~/.config/systemd/user/axon.service`, bound to `graphical-session.target` |

### What gets registered

`daemon install` registers a daemon that lives inside the install it was invoked from. It copies the
binary nowhere, with [one exception](#install-from-a-permanent-path) that concerns only the folders
Axon's own macOS installer used to make. Which executable of that install it names depends on the platform, and
on macOS the answer is decided by the operating system's privacy model rather than by convenience.

On macOS the release ships one `Axon.app`. Its main executable, `Contents/MacOS/Axon`, is the
daemon, built from `rust/axon-mac`. The CLI at `Contents/Resources/bin/axon` is a client of
it that also registers it, and the menu is nested at `Contents/Library/Applications`. **`daemon install`
registers the main executable**, argument-less, beside the menu. macOS attributes a privacy grant —
Accessibility, Screen Recording — to a bundle identity only for that bundle's *main* executable;
anything else, including a helper binary under `Contents/Resources`, is recorded against its
absolute path. A grant keyed by path would make an install at a new path a new subject in System
Settings and demand a fresh human approval, while grants held by the main executable ride
`CFBundleIdentifier` and survive upgrades and moves alike.
The nested menu is a TCC subject of its own that asks for nothing, so it holds no grant to lose.
Code signing plays no part in this; the designated requirements are stable across releases.

The main executable decides what to do from how it was started. Under launchd its job sets
`AXON_DAEMON_MANAGED_BY_LAUNCHD=1`, and it serves. A person opening the app (Finder, Spotlight,
`open`) wants the daemon and its menu running, which is `axon start`'s job; a hand-launched second
daemon would only lose the socket lock to the one launchd owns. Such an open reaches the main
executable by one of two routes:

- **A daemon is running.** The launchd daemon checks in with LaunchServices as soon as it owns the
  socket, so it is the app's running instance, a `UIElement` application with no Dock icon. An open
  starts no new process: LaunchServices sends the daemon an open-application or reopen-application
  Apple event, and the daemon answers by running the bundled `axon start` without waiting for it.
  A quit menu comes back, a running menu is left alone, and no second daemon starts. Events that
  arrive while that `start` still runs are already answered by it.
- **No daemon is running.** The open starts the main executable with no verb and no managed key,
  and it runs the bundled `axon start` and exits with its status.

Both routes apply the same identity gate (`launcher::opened`). A bundle with any identifier other
than `com.bleugreen.axon` runs nothing and logs why to `~/Library/Logs/Axon/open.log`, so a bench
or development bundle cannot reach the production registration by being opened. Either route logs
a failed `start` there too. `serve` remains an explicit verb for development and benches.

The daemon's check-in has one ordering constraint, which `rust/axon-mac/src/reopen.rs` owns. The
first Apple Event Manager call in a process (a browser verb's send, or the menu's consent poll)
creates its Apple event port, and LaunchServices records that port only at check-in. A daemon that
checked in afterwards, as one that checks in lazily at its first screen capture does, is registered
with no reachable port, and every open fails with -600. So the daemon checks in before anything
else touches Apple events. It receives events with the audit trailer the Apple Event Manager
authorizes senders from, and its own waiting sends name a private reply port, so their replies
never pass through the receiver.

When it matters which copy is opened, name the path. `open -b com.bleugreen.axon` picks whichever
registered copy LaunchServices prefers, and a stale `/Applications/Axon.app` sharing the identifier
can win.

`daemon install` refuses rather than degrades when it cannot register a complete bundle. From a CLI
outside `Axon.app` it exits 1 explaining that the macOS daemon ships only inside `Axon.app`, and
pointing at `scripts/package-app`, or at `cargo run -p axon-mac -- serve` with `AXON_SOCKET_PATH`
for development; a bundle missing the daemon or the menu executable is refused the same way. It
prints the identity it registered, because the grants depend on it.

Windows and Linux have no equivalent per-application grant, and register the invoking executable
with `serve`.

### The launchd label is not the bundle identifier

On macOS two different identities name Axon, and each tool accepts exactly one of them:
`launchctl` takes the launchd label `dev.axon.daemon`, while `tccutil` and `open -b` take the
bundle identifier `com.bleugreen.axon`. Only the identifier is visible in ordinary use — it is what
System Settings shows and what privacy grants are recorded against — so an operator reaching for
`launchctl bootout` will guess it and be told there is no such service. `axon status` therefore
prints the label with the registered path (`Registration: dev.axon.daemon -> ...`), which is the
exact string `launchctl bootout gui/$UID/<label>` wants.

### Finishing an update

The in-app updater on macOS is the bundled CLI's `axon update`, which the menu runs and whose progress
it shows. It accepts a downloaded bundle only when it carries
the daemon, the CLI, and the nested menu (`com.bleugreen.axon.menu`) at the release's version, signed by
the team that signed the CLI asking.
Versions before 0.4.1 also require the editor that releases before 0.5.0 nested there, so they
refuse 0.5.0 and later. The command replaces the bundle it runs from, or puts the release at
`~/Applications/Axon.app` when it runs from a version folder, and starts nothing. The menu then hands the re-registration to a one-shot LaunchAgent labelled
`dev.axon.updater` that runs the new bundle's `Contents/Resources/bin/axon daemon install`. A
separate job is structurally necessary: re-registering boots out `dev.axon.menu`, and the menu that
started the update is that job's process, so it cannot survive its own bootout to see the install
through. The finisher's `daemon install` re-registers both jobs. The finisher is never kept alive,
and it removes its own plist when it is done; the menu leaves a finisher that is still running
alone, because the install starts the new menu before it finishes.

The release installers keep external client paths separate from that registration truth. Windows
maintains `%LOCALAPPDATA%\Axon\current` as a junction to the active versioned directory and includes
an `axon.exe` hard link to the signed `axon-win.exe`; Linux maintains
`~/.local/lib/axon/current` as a symlink. On macOS `install.sh` makes the `~/.local/bin/axon` symlink,
which leads into `~/Applications/Axon.app`. MCP configurations must use the resolved absolute form of
those stable paths; `%LOCALAPPDATA%` and `~` are shell notation, not portable process-launch expansion.
On Windows and Linux an upgrade repoints the alias while Task Scheduler or systemd continues to record
the immutable versioned daemon path, so clients and daemon advance together without making registration
mutable. On macOS an upgrade replaces the app in place, so neither the link nor the path launchd records
changes.

The installer owns the `current` alias because it owns the versioned directories the alias selects. The
`daemon install` command deliberately does not move it: that command only registers the immutable
install it was invoked from. A consumer that provisions release archives without Axon's installers
must therefore create or atomically repoint `current` itself after daemon readiness succeeds. The
alias must expose `axon.exe` on Windows (a hard link or copy of `axon-win.exe`) and `axon-linux` on
Linux.

### Install from a permanent path

**The registered path is the one you invoked from; nothing is copied.** There is one exception, on
macOS: an install that Axon's own installer or updater put in `~/.local/lib/axon/<version>`, marked by
the `.axon-install-complete` file beside its `Axon.app`, first copies itself to
`~/Applications/Axon.app` and is registered from there. If it cannot, it says why on stderr and is
registered where it is. Do not use that folder and marker for an install of your own.

On macOS, keep the path the same from one version to the next as well, and replace the bundle in place.
Privacy grants follow the bundle identifier, but macOS records consent to capture the screen by path for
an app outside `/Applications`, so each new path raises its "bypass the system private window picker"
alert at the first capture.

Invoking `daemon install`
from a build directory, an unpacked temporary directory, or a CI workspace registers a path that
disappears, leaving a registration that can never start again. Install from the permanent location
the binary will live at. This holds for the app registration too: the path stops mattering to
permissions, but launchd still has to find the bundle.

The CLI resolves symlinks before registering, and warns on stderr when the resolved path looks
temporary or build-scoped. The warning is not a refusal; a consumer that knows better can proceed.

Any path the filesystem allows is registered faithfully, including one containing spaces or a
literal `%`. On Linux the executable is quoted and escaped for the systemd unit, because
`ExecStart=` is tokenized on whitespace and `%` introduces a specifier; an install from
`/opt/Axon Stable/axon-linux` would otherwise register a unit that tries to run `/opt/Axon`.

`status --json` reports the registered path, so a consumer that pinned a version can compare the
registration against the install path it expects instead of assuming they agree.

### Readiness

A socket file or a named pipe existing proves only that some process bound it, which is exactly
what a half-started daemon leaves behind. Readiness is a successful authenticated health round
trip and nothing weaker. `daemon install` and `daemon restart` wait for that round trip before
returning. On macOS the answer must also come from the program just registered, read from the
report's `daemon.provenance.executablePath`, so a stray daemon still holding the socket cannot pass
for it.

### Exclusive ownership

One server owns an endpoint at a time. A second daemon refuses to serve rather than displacing the
running one, so an embedding consumer cannot install its way past an `Axon.app` already serving the
default path: stop that server, or give the daemon an endpoint of its own with `AXON_SOCKET_PATH`.
Ownership is released when the owning process exits, including when it crashes, so a restart never
needs a cleanup step.

A daemon that loses the race exits rather than lingering, and launchd restarts it on its throttle
interval until the endpoint frees up. That is what makes a contended login self-healing instead of
something a person has to notice: the registration stays correct, and the daemon takes over the
moment the incumbent leaves. Note that `daemon install` still reports ready in this case, because
the health round trip it waits for is answered by whoever owns the endpoint.

Because launchd keeps the registered daemon alive, killing it restarts it rather than stopping it,
and **Quit Axon Menu** stops only the menu. `shutdown` stops the running daemon and `daemon
uninstall` removes the registration; those are the controls that mean what they say once a
registration exists.

On macOS ownership is an exclusive advisory lock taken before the socket is bound, and the refusal
names the process holding it. On Windows the pipe is created as a single instance and the operating
system enforces the same rule.

On Linux, a host with no graphical session is the one exception: the unit is enabled but
deliberately not started, because it is bound to `graphical-session.target` and has no desktop to
automate yet. Install reports the registration, names the reason, and exits 0.

### Exit codes

| Code | Meaning |
| --- | --- |
| 0 | A lifecycle operation succeeded, or status successfully described any state — including a daemon that is not running |
| 1 | The command was used correctly and could not be completed |
| 2 | The command was used wrongly |
| 3 | Not from a lifecycle command: the daemon answered that an action was not delivered or a wait did not succeed. See [the command line](../docs/tool-surface.md#cli) |

Diagnostics go to stderr, so `status --json` stdout stays a single parseable line.

### Interactive session

Axon automates a logged-in desktop, so the daemon must run in one. A daemon in a Windows service
session can bind its pipe and answer requests while being structurally unable to see a window, and
a Linux host at the greeter has no accessibility bus at all. Both are reported as degraded status
rather than treated as failures — see `session` below.

## The health-v1 status document

`status --json` emits one document described by `schema/health-v1.schema.json`. The fixtures in
`schema/fixtures/health/` are the shared examples. The document is `axon-core::health` on every
platform and is tested against those files, and the macOS daemon fixtures are
generated from `axon-mac`'s own health code path.

Degradation is data. A daemon that is not running, a host at a login greeter, and a denied
Accessibility grant all produce schema-valid documents rather than transport errors, and all exit
0. A consumer that only handles the healthy shape is misreading the contract.

This document is the CLI's, and the socket's `health` method does not return it. The socket answers
with the daemon's own `DaemonReport`, whose fields are flat: `ready`, `processId`, and `endpoint`
sit at the top level rather than inside a `daemon` object, and there is no `schemaVersion` or
`registration`. The difference is not an inconsistency to be reconciled. `status --json` describes
an install, so it must be able to describe a daemon that never answered, which is why readiness is
nested under a subject that may be absent. A report read off the socket came from a daemon that is
already serving. A programmatic client should read the socket shape and let the SDKs do it; a tool
that consumes `status --json` should read `health-v1`.

```json
{
  "schemaVersion": "health-v1",
  "version": "0.5.0",
  "platform": "macos",
  "daemon": {
    "running": true, "ready": true, "endpoint": "/tmp/axon.sock", "processId": 4210,
    "provenance": { "backend": "rust-axon-mac", "executablePath": "/Applications/Axon.app/Contents/MacOS/Axon", "processId": 4210, "version": "0.5.0" },
    "shellContract": 2
  },
  "registration": {
    "registered": true, "mechanism": "launchd", "path": "/Applications/Axon.app/Contents/MacOS/Axon",
    "jobs": [
      { "label": "dev.axon.daemon", "loaded": true, "processId": 4210, "path": "/Applications/Axon.app/Contents/MacOS/Axon" },
      { "label": "dev.axon.menu", "loaded": true, "processId": 4211, "path": "/Applications/Axon.app/Contents/Library/Applications/Axon Menu.app/Contents/MacOS/AxonMenu" }
    ]
  },
  "session": { "interactive": true, "graphical": true },
  "permissions": [{ "name": "accessibility", "granted": true }],
  "capabilities": [{ "capability": "enumerate", "usable": true }]
}
```

### Fields

- **`schemaVersion`** is this contract's identity. **`version`** is the product SemVer. They are
  versioned independently: a product release never changes the schema major on its own.
- **`daemon`** describes the process. `running` means a daemon answered on the local transport;
  `ready` means it answered after its accessibility backend finished initializing, and on macOS
  also that it holds Accessibility in an interactive graphical session. `endpoint` is the local
  socket path or pipe name — always local. `provenance`, from a daemon that publishes it, names
  the implementation that answered (`backend`: `rust-axon-mac`, `rust-axon-win`, or
  `rust-axon-linux`), the `executablePath` actually serving, its `processId`, and its `version`;
  `executablePath` can differ from `registration.path` when something other than the registration
  holds the endpoint. `shellContract` is macOS only: the version of the daemon-to-menu contract
  the daemon serves, which the menu checks before it offers anything.
- **`registration`** describes the start-at-login entry and is owned by the CLI, not the daemon.
  `path` is what the platform will actually run. On macOS `jobs` lists both launchd jobs, each with
  whether launchd has it `loaded`, its `processId` while it runs, and the `path` its plist names;
  `registered` and `path` above describe the daemon job alone.
- **`session`** describes the session the reported daemon occupies, or the session the reporting
  CLI occupies when no daemon is running. `interactive` is a logged-in user session rather than a
  service session; `graphical` is a usable desktop rather than a greeter.
  `accessibilityEnabled` is the session's own accessibility switch where the platform has one:
  Linux reports `org.a11y.Status.IsEnabled`, and an absent field is no claim rather than false.
  A session can be interactive, graphical, and still carry a `reason` — that is exactly the
  Linux session whose accessibility is switched off, and it is why the two booleans alone are not
  a health check.
- **`permissions`** lists the operating-system grants that gate automation. An absent entry means
  the platform has no such gate, not that it is granted. macOS reports `accessibility` and
  `screenRecording`; Linux reports `accessibilityBus`; Windows applies no per-application gate and
  reports an empty list.
- **`capabilities`** always carries one entry per known capability. A capability the running build
  cannot serve is reported present and unusable rather than omitted, so a consumer can tell "not
  supported here" from "this Axon is older than my vocabulary".

### Reason codes

`reason` is a stable kebab-case code meant to be branched on. `detail` and `restriction` are
human-readable prose and must never be parsed.

| Code | Meaning |
| --- | --- |
| `daemon-not-running` | No daemon answered on the local transport |
| `daemon-not-ready` | A daemon answered before its backend finished initializing |
| `daemon-unreachable` | A daemon accepted a connection and then failed to answer |
| `version-skew` | A daemon answered, but not with a document this build can read: the running daemon is a different version from the CLI asking it |
| `not-registered` | No start-at-login registration is present |
| `not-interactive-session` | The reporting process is in a service session |
| `no-graphical-session` | The user session has no usable desktop |
| `accessibility-not-granted` | macOS has not granted Accessibility trust to the daemon identity |
| `screen-recording-not-granted` | macOS has not granted Screen Recording to the daemon identity |
| `automation-not-granted` | The requested macOS browser has not granted Axon Apple Events Automation; operation errors include the target app, `denied` or `notDetermined` authorization state, and the `leg` that produced the decision |
| `session-bus-unavailable` | The user's session D-Bus is not reachable |
| `atspi-unavailable` | The AT-SPI accessibility bus is absent or refused a connection |
| `accessibility-disabled` | The session's accessibility switch is off, so every application that reads it at startup is missing from the bus |
| `wayland-restricted` | Wayland's security model forbids the operation for an unprivileged client |
| `portal-authorization-required` | A desktop portal authorization flow is required first |
| `no-x-display` | No X display is reachable, so there is no synthetic input device |
| `no-window-manager` | The X11 session has no EWMH-capable window manager, so the foreground can be neither read nor activated |
| `no-xtest` | The X server does not provide the XTEST extension, so synthetic input cannot be posted |
| `not-implemented` | This build does not implement the capability on this platform |
| `unknown` | The state could not be determined and no more specific code applies |

New codes may be added within `health-v1`. Treat an unrecognized code as an unspecified
degradation rather than a parse failure.

Automation is intentionally not a process-global `health-v1` permission. macOS grants control of
Safari and Google Chrome independently, so Axon reports `automation-not-granted` in the failing
`navigate`, `windows`, or `tabs` JSON-RPC error. The error remains `-32603`; callers branch on its
structured `data.reason`, not the human-readable remediation text.

`data.leg` names which call produced the decision: `checked` for the silent authorization check that
every browser verb performs, `prompted` for the consent dialog that only the daemon menu's Browser
Automation item can raise, and `executed` for an Apple event the target refused after a check had
passed. Browser verbs never prompt, so a verb error always carries `checked` or `executed`; the field
is additive and a consumer that has never seen it can ignore it. The Rust macOS daemon sends its
events with the do-not-prompt flag, so an event whose consent the check did not foresee reads
`authorization: notDetermined` at the `executed` leg rather than raising a dialog.

### Capability vocabulary

`enumerate`, `capture`, `retainedHandles`, `observeChanges`, `invoke`, `readValue`, `setValue`,
`focus`, `scroll`, `pointerInput`, `keyboardInput`, `screenshot`, `hitTest`.

The list is published as `$defs/knownCapabilities` in the schema and grows additively. It is not
closed; a consumer must tolerate a capability key it has never seen.

On macOS `observeChanges` is unusable with reason `not-implemented` even when every grant is held.
The daemon has no Accessibility event observer: `look(since:)` is answered by comparing a fresh
capture with the retained one, and `wait_for_value` and `wait_for_stability` poll. Those tools work;
the capability entry reports only that no event stream backs them.

### Degraded examples

Each of these is a fixture in `schema/fixtures/health/`, and each is a state a consumer should
expect to see in production.

- **No daemon.** `daemon.running` and `daemon.ready` are false with reason `daemon-not-running`,
  every capability is unusable for the same reason, and permissions the CLI cannot confirm without
  the daemon are reported ungranted with that reason rather than guessed at.
- **macOS Accessibility denied.** The daemon answers but is not ready, with reason
  `daemon-not-ready`, and `accessibility` is ungranted. No capability is usable, and that includes
  listing applications and screenshots, because the macOS daemon names an application, and the
  window to capture, through the Accessibility API. Screen Recording is reported from its own TCC
  row and can read granted at the same time.
- **Windows service session.** `session.interactive` is false with reason
  `not-interactive-session`. This is what a remote-shell install looks like, and it is why
  registration alone is not evidence that automation will work.
- **Linux at the greeter.** `session.graphical` is false with reason `no-graphical-session` and
  `accessibilityBus` is ungranted with reason `atspi-unavailable`. The registration can still be
  present and correct; the desktop simply is not up yet.
- **Linux with accessibility switched off.** The daemon is ready, the desktop is up, and
  `session.accessibilityEnabled` is false with reason `accessibility-disabled`. Capture stays
  usable, because it is: GTK applications publish on the bus either way. What is missing is
  Chromium and everything embedding it — Electron and Chromium-backed webviews — which read that
  switch once at startup and never join the bus while it is false. A consumer that treats an empty
  or browser-less desktop as an Axon fault should read this field first. Switching it on does not
  reach an application that is already running, so the fix is to enable accessibility for the
  session and restart the applications; Axon reports the state and does not change it.
- **Linux under Wayland.** The daemon is ready, but `pointerInput` and `keyboardInput` are unusable with reason `wayland-restricted`. App-scoped screenshot health remains unusable with `portal-authorization-required`; an authorized ScreenCast stream cannot prove it belongs to an application and never changes that global fact. The separate Linux-only `capture_screen` operation captures a user-selected WINDOW source without app or tree fields. It may prompt on first use or stale restoration, but never at daemon startup or during health.

### Compatibility

Within `health-v1`:

- Producers may add fields and capability keys. Consumers must ignore what they do not recognize.
- Required fields keep their names and their meanings.
- Removing a required field, or changing what one means, requires a new schema major.

Product releases are versioned independently and may add fields within the same schema major. A
consumer should validate `schemaVersion` and refuse a major it does not implement; both Axon
implementations do exactly that and reject an unknown major rather than parsing it optimistically.

## Tools unavailable on macOS

One tool answers with a typed refusal on macOS rather than acting. `drag` stays in the CLI, the
SDKs, and the MCP tool list, but the daemon refuses it with JSON-RPC `-32004` and capability
`PointerDrag`, reason `not-implemented`. It is statically absent from the macOS daemon rather than
gated on permissions, so no grant or session state changes the answer.

## Redaction

The text in `look`, `look(since:)`, and `wait_for_stability` answers is redacted where it matches
Axon's built-in rules for credentials, financial data, and personal data. Other answers and
screenshots can still carry such text; see
[What is not withheld](tool-surface.md#what-is-not-withheld). Before 0.4.0 Axon could also redact values found in a
1Password-backed index that `axon refresh-secrets` built; that capability and
its command are gone, and `daemon install` deletes the index file an earlier
release left at `~/Library/Application Support/Axon/active-credential-index.json`. It leaves the
HMAC key in the Keychain, because deleting another binary's Keychain item can raise a prompt during
an otherwise silent upgrade; `security delete-generic-password -s
com.bleugreen.axon.active-credential-index -a hmac-key-v1` removes it.

## Non-goals

These are settled and will not change:

- No remote protocol, no network listener, no authentication layer. Axon's authorization is the
  operating system's own same-user access control on a local socket or pipe.
- No consumer-specific code paths. Every integration uses the same facade and lifecycle contract.
