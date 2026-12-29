# axn/302 bench: a signed 0.4.1 updating to a build without recording

bgsrv-mac, 2026-12-29. The questions were whether the published 0.4.1 can update to a build with
recording, replay and every input hook removed, whether its grants carry over, and whether macOS is then
asked for fewer permissions. It updates, the grants carry over, and macOS is asked for exactly the same
things.

The same script ran twice:

| Run | Time (PST) | Build under test | Result |
| --- | --- | --- | --- |
| 1 | 01:53 to 01:55 | Release dry run 52494372456 at `71b221ae` | 16 of 18 judged steps passed. Pointer click and scroll were refused on both builds |
| 2 | 11:24 to 11:25 | Release dry run 52594383673 at `e83a7799` | 18 of 18 passed |

Only tests, a test recording, docs and bench evidence changed between those two commits. Every build was
labelled 0.4.1, the same as the release it replaced, so executables are told apart by checksum:

| Bundle | sha256 of `Contents/MacOS/Axon` |
| --- | --- |
| Published 0.4.1 | `debbb87e8e18fed1e6160cf217d91bb785dc29e37f28d46d2ae84dd2ddc74dd1` |
| Run 1 | `3ec16e27c1da0383a400fb794fb3d419654e21d213aa4c3fa3f972ef748477bb` |
| Run 2 | `585518e8d1e5b9555a7194f2fe45060ec6ee41acf6dcc9b8580e2a361dfdcf6f` |

## Files

| File | What it is |
| --- | --- |
| `transcript-run1.jsonl`, `transcript-run2.jsonl` | Each complete run, one JSON object per step |
| `bench.py` | The driver, exactly as run both times (sha256 `8660c1c6...`) |

The installer harness is [`../axn303/update-bench.swift`](../axn303/update-bench.swift). The health
response captured in run 1 is `sdk/fixtures/socket-health-macos.json`, which both SDK suites use; run 2's
differs only in the process id. The privacy logs and full grant tables stay on that Mac because they name
other applications.

## Results of run 2

| Step | Verdict | What was measured |
| --- | --- | --- |
| 0, 1 | pass | Preconditions, a harmless launchd job loaded and removed, an identical backup |
| 2 published calls | pass | Look, screenshot, invoke, semantic click, pointer click, scroll and keyboard |
| 3 installer | pass | 0.4.1's own code verified and installed the build |
| 3 candidate calls | pass | The same calls gave the same answers, including pointer click and scroll |
| 3 updated | pass | Both jobs running from the new build, Accessibility and Screen Recording granted, a screenshot returned |
| 4 removed surface | pass | 15 removed methods answer `-32601`; the tool list has no `run` or `save` |
| 4 health | pass | 13 capabilities, menu contract 2 |
| 4 example, twice | pass | The script in `docs/releases/0.5.0.md` printed 5 and Calculator showed 5, first with `7 + 8` left pending |
| 5 to 7 menu | pass | Agrees with the daemon, says when it is not running, and recovers in the same process |
| 8 restore | pass | The published 0.4.1 back, identical to the backup, with both jobs and both grants |
| 9 grants | pass | 120 rows before and after, none added or removed |
| 9 permission requests | pass | The same services and counts for both builds |

## The two failures in run 1

`2-published-calls` and `3-candidate-calls` failed. Pointer click and scroll answered `-32003`, "the point
is not over a window of the application it was aimed at", on both builds. A check of the desktop after the
run found a macOS "Force Quit Applications" window above Calculator, covering the key the script aims at.
Refusing to click through another window is what Axon should do.

Before run 2, with the operator's approval, the thread running the bench pressed Ignore on a "Server
connections interrupted" alert, resumed Messages, Safari and Terminal in the Force Quit window, and closed
it. It left open an "Accessibility Access" prompt for `cairn-exec`, which is not Axon's.

## Permission requests

Privacy requests the daemon made during the launch and the calls, the same for both builds in each run:

| Service | Run 1 | Run 2 |
| --- | --- | --- |
| Accessibility | 5 silent checks | 4 silent checks |
| Screen Recording | 5 silent checks | 5 silent checks |
| Posting events | 1 silent check, 1 request | 1 silent check, 1 request |
| Input Monitoring | 2 silent checks | 2 silent checks |

Run 2 covers a delivered pointer click and scroll; run 1 does not. We did not look into why run 2 made one
fewer Accessibility check.

Axon's code calls no Input Monitoring API. In run 1's log, Axon Menu, Calculator and
ThemeWidgetControlViewService each show the same pair, one from the process and one from WindowServer. We
read it as macOS's own check when a process connects to the window server; that reason is an inference.

The short recording made on the published build logged no requests from the daemon in either run.

## The menu differed between the runs

The new build's menu offered "Browser Automation..." in run 1 and not in run 2. The menu shows that item
only while the daemon says a browser still needs consent. Safari, which Axon may already control on this
Mac, had just been resumed before run 2. That is the likely reason; it was not tested.

## What this did not show

- **What the pointer click and scroll did in Calculator.** Both reported success, which means the events
  were posted. The script did not read Calculator afterwards.
- **A change of version number.** Repeat the run on the real 0.5.0 candidate.
- **The menu starting the update.** The harness called 0.4.1's installer code directly.
