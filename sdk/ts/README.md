# axon-cmd

A dependency-free TypeScript client for the Axon daemon. It speaks the daemon's JSON-RPC socket
directly, and its per-tool method signatures are generated from `schema/tool-surface-v1.json`, so
the client describes the same tool surface the daemon implements or CI fails.

The Python client is published under the same name on PyPI.

## Install

```sh
npm install axon-cmd
```

```sh
bun add axon-cmd
```

**This package is not the daemon.** It is a client for one, so Axon has to be installed separately
and running before any call succeeds — see [Install Axon](../../docs/install.md). `Axon.connect()`
is where that is checked, and it throws there with a reason rather than at the first action.

Versions track the daemon: `axon-cmd 0.5.0` is generated from the 0.5.0 tool surface and warns when
it connects to a daemon reporting something else. Pin the pair when reproducibility matters.

The package has zero runtime dependencies, ships ESM with type declarations, and runs on Node 20+
as well as Bun. Bun is only needed to build and test it from a checkout.

## Use

```ts
import { Axon } from "axon-cmd";

const axon = await Axon.connect();          // health handshake; throws if the daemon is not ready
const app = axon.app("Safari");

await app.look();                           // remembers its since token and the process it named
await app.click("checkout/submit");         // semantic names come from look
await app.type("form/email", "ada@example.com");
await app.waitForValue("status", { contains: "Done" });
console.log(await app.changedSince());      // macOS only; no argument: the handle has the token
```

`Axon.connect` calls `health` first, so a script fails at connect with a clear reason rather than
at its first action. It warns when the daemon's version differs from the one this client was
generated for, and when the daemon is serving but has not been granted a permission, since that
otherwise surfaces much later as an unexplained refusal.

`axon.health` is the daemon's own report — flat `ready`, `platform`, `version`, `processId`,
`endpoint`, plus `session`, `permissions`, and `capabilities`. It is not the `health-v1` document
that `axon status --json` prints; that one nests a `daemon` object because it also has to describe
an install whose daemon never answered.

## What the client holds, and what it does not

An `App` handle holds exactly two pieces of state: the newest `since` token that app produced, and
the process id its look named. The token is what makes `app.changedSince()` need no argument; read
it as `app.lastSince`. The process id is what keeps a script bound to the app instance it observed,
rather than re-resolving a name that may now match a different window or a relaunched process. If the
app is relaunched, calls through the old handle fail; make a new one with `axon.app(...)`.

Everything else belongs to the daemon:

- **Waiting is never client-side.** `waitForValue` and `waitForStability` are single socket calls
  that the daemon polls behind. There is no retry loop in this package.
- **Results are the daemon's.** `look` returns the raw structured snapshot; this client does not
  render the observation DSL that MCP and the CLI produce. `changedSince` likewise returns the
  daemon's answer unaltered; see [What changed](#what-changed).
- **A refusal is not an error.** A JSON-RPC error throws `AxonRpcError`, because the request never
  reached its tool. An action that was refused resolves normally with `refusal` on the result;
  deciding what to do about a policy refusal is the caller's job.
- **Check `dispatchSuccess` after a click, not `success`.** `dispatchSuccess` says the action was
  delivered. `success` also needs the daemon to have confirmed the effect, which it never can for a
  click, so a click that worked still reports `success: false`. To learn what it did, use
  `waitForValue`, or look again.

### What changed

`changedSince()` compares the app's windows now with the last `look()` or `changedSince()` on the
same handle. The answer has one of these keys:

| Key | Meaning |
| --- | --- |
| `unchanged` | `true`: nothing compared is different |
| `diff` | `added`, `removed` and `changed` elements; each change gives the element's `name`, the `field`, and its `from` and `to` |
| `observation` | The whole app again, without a diff. `note` says why: `diff-exceeded-threshold` when more than half of the elements differ, `baseline-expired` when the daemon no longer has the earlier look, for example after it restarted |

It compares every element's role, label, value, description, identifier, actions, editability and
child count. It does not compare menu bars, focus, enabled state or frames. An element named after
its own text, such as a display, can appear as one removed and one added rather than as changed.

It always captures the whole app, so compare with a `look()` that did not set `childDepth`.
To wait for a change instead of checking once, use `waitForValue` or
`waitForStability({ condition: "changed" })`.

Only the macOS daemon can do this. On Windows and Linux `look` returns no `since` token, and
`changedSince()` throws.

`axon.supports("navigate")` answers from the generated availability map, without a round trip, so a
script can tell that a tool is absent on the connected platform before calling it. The daemon
remains the authority on whether an advertised tool is usable right now.

## Transport

`Axon.connect()` uses `SocketTransport`, which implements the daemon protocol: connect, write one
newline-terminated JSON-RPC request, read one newline-terminated response, close. One connection
carries one call. It defaults to a 30-second timeout, 300 seconds for `wait_for_value` and
`wait_for_stability`, and refuses a response larger than 64 MiB.

The endpoint defaults to `AXON_SOCKET_PATH`, then to the platform's own: `/tmp/axon.sock` on macOS,
`$XDG_RUNTIME_DIR/axon-v1.sock` on Linux, and the `axon-v1` named pipe on Windows.

**There is no network transport, and there will not be one.** Axon's trust boundary is local: it
speaks only to the same user on the same machine. A consumer that needs to reach a daemon across a
machine boundary supplies its own transport and its own authorization, by implementing the
`Transport` interface and passing it to `Axon.connect({ transport })`. See
[`docs/embedding.md`](../../docs/embedding.md).

## Generated code

`src/generated.ts` is generated by `sdk/generate.ts` and must not be edited. After changing the
tool surface, run `scripts/check-tool-surface --write` from the repository root, which regenerates
the schema artifact and this client together. `scripts/check-sdk-ts` fails when the two disagree.

```sh
bun run typecheck   # types, including the tests
bun test            # against a fake daemon on a Unix socket; no daemon required
bun run build       # emits dist/ for Node consumers
```

From the repository root, `scripts/check-sdk-ts-package` builds and packs the tarball, asserts what
it contains and what its manifest claims, and installs it into an empty consumer to prove the ESM
import under both Node and Bun. It reaches no registry, and it is what a release runs before
publishing.
