# axn/302 bench: a signed 0.4.1 updating to a build without recording

bgsrv-mac, 2026-12-29 01:53 to 01:55 PST. The questions were whether the published 0.4.1 can update to a
build with recording, replay and every input hook removed, whether its grants carry over, and whether
macOS is then asked for fewer permissions. It updates, the grants carry over, and macOS is asked for
exactly the same things. **Two of the 18 judged steps failed**, so pointer clicks and scrolling on this
build are not proven here.

The build was the notarized macOS artifact of Release dry run 52494372456 at `71b221ae`. It was labelled
0.4.1, the same as the release it replaced, so executables are told apart by checksum:

| Bundle | sha256 of `Contents/MacOS/Axon` |
| --- | --- |
| Published 0.4.1 | `debbb87e8e18fed1e6160cf217d91bb785dc29e37f28d46d2ae84dd2ddc74dd1` |
| Build under test | `3ec16e27c1da0383a400fb794fb3d419654e21d213aa4c3fa3f972ef748477bb` |

## Files

| File | What it is |
| --- | --- |
| `transcript.jsonl` | The complete run, one JSON object per step |
| `bench.py` | The driver, exactly as run (sha256 `8660c1c6...`) |

The installer harness is [`../axn303/update-bench.swift`](../axn303/update-bench.swift). The health
response the run captured is `sdk/fixtures/socket-health-macos.json`, which both SDK suites use. The
privacy logs and full grant tables stay on that Mac because they name other applications.

## Results

| Step | Verdict | What was measured |
| --- | --- | --- |
| 0, 1 | pass | Preconditions, a harmless launchd job loaded and removed, an identical backup |
| 2 published calls | **FAIL** | Look, screenshot, invoke, semantic click and keyboard worked; pointer click and scroll were refused |
| 3 installer | pass | 0.4.1's own code verified and installed the build |
| 3 candidate calls | **FAIL** | The same answers as step 2, including the same two refusals |
| 3 updated | pass | Both jobs running from the new build, Accessibility and Screen Recording granted, a screenshot returned |
| 4 removed surface | pass | 15 removed methods answer `-32601`; the tool list has no `run` or `save` |
| 4 health | pass | 13 capabilities, menu contract 2 |
| 4 example, twice | pass | The script in `docs/releases/0.5.0.md` printed 5 and Calculator showed 5, first with `7 + 8` left pending |
| 5 to 7 menu | pass | Agrees with the daemon, says when it is not running, and recovers in the same process |
| 8 restore | pass | The published 0.4.1 back, identical to the backup, with both jobs and both grants |
| 9 grants | pass | 120 rows before and after, none added or removed |
| 9 permission requests | pass | The same services and counts for both builds |

## The two failures

Pointer click and scroll answered `-32003`, "the point is not over a window of the application it was
aimed at", on both builds. A check of the desktop after the run found a macOS "Force Quit Applications"
window above Calculator, covering the key the script aims at. Refusing to click through another window
is what Axon should do. The refusals show nothing about whether a delivered click or scroll works on
this build, and the macOS live lane does not test either one.

## Permission requests

The daemon made the same requests before and after: Accessibility, Screen Recording, permission to post
events, and two silent Input Monitoring checks. Axon's code calls no Input Monitoring API. In the same
log, Axon Menu, Calculator and ThemeWidgetControlViewService each show the same pair, one from the
process and one from WindowServer. We read the pair as macOS's own check when a process connects to the
window server; that reason is an inference.

The short recording made on the published build logged no requests from the daemon.

## What else this did not show

- **A change of version number.** Both bundles were labelled 0.4.1. Repeat the run on the real 0.5.0
  candidate.
- **The menu starting the update.** The harness called 0.4.1's installer code directly.
