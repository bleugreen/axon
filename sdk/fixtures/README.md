# Recorded socket responses

What a live Axon daemon actually answered over its JSON-RPC socket, kept here rather than inside
one SDK's tests because every SDK's fake daemon replays them. A recording only one language holds
is a recording the other can drift away from without anything noticing.

## The rule these exist to enforce

**A fake daemon replays recordings of the socket, never a fixture from `schema/fixtures/`** unless
that fixture is known to describe the socket rather than a facade. `health` is the one that differs:
over the socket it returns the flat `DaemonReport` from `Sources/AxonClient/HealthStatus.swift`, while
the nested `health-v1` document is what `axon status --json` synthesizes, including for a daemon that
never answered at all.

A fake that replays a facade document agrees with a wrong client instead of failing it. The
TypeScript SDK passed twenty-nine green tests that way while unable to connect to a real daemon.

A recording from a retired daemon fails the same way. Until 0.5.0 the look recordings here came from
the Swift 0.3.6 daemon, so both suites passed while `changed_since()` always raised against the Rust
one. Record these again when the daemon's answers change shape.

## What is here

All of these are from the Rust macOS daemon as 0.5.0 ships it; the builds were still labelled 0.4.1.
A test in each SDK compares the health recording with `schema/health-v1.schema.json`, so record that
one again when a capability is added or removed.

| File | Call |
| --- | --- |
| `socket-health-macos.json` | `health` on a daemon with both permissions granted |
| `socket-look-calculator-macos.json` | `look` with `depth: 0`, so windows and menu bars without their subtrees |
| `socket-look-since-unchanged-macos.json` | `look(since:)` with nothing changed |
| `socket-look-since-diff-macos.json` | `look(since:)` after pressing 7. The display's text is part of its name, so it appears as removed and added |
| `socket-click-calculator-macos.json` | the semantic `click` that pressed 7: `dispatchSuccess: true` and `success: false`, because no click can read back its effect |
| `socket-click-refused-macos.json` | a screen-point `click` under the default `backgroundOnly` policy, which macOS cannot deliver in the background |

## Recording them

Open Calculator in its Basic view and run `python3 sdk/fixtures/record.py sdk/fixtures`. It records
everything here except health. For another response, record it from a running daemon and commit the
result object verbatim: the JSON-RPC `result`, not the envelope around it. Do not hand-edit a
recording into the shape a test wants; a test that needs a shape no daemon produces is a test
asserting the wrong thing.
