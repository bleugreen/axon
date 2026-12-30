# axn/318 bench: a signed 0.4.1 updating to a build with a Rust command line

bgsrv-mac, 2026-12-30. The questions were whether the published 0.4.1 accepts and installs a bundle whose
`Contents/Resources/bin/axon` is a different program with a helper beside it, whether every command works
from a terminal, and whether macOS records anything new. It installs, every command does what the bench
expects of it, and no privacy grant changed.

| Run | Time (PST) | Bench from | Result |
| --- | --- | --- | --- |
| 1 | 00:10 to 00:13 | `7298937e` | Stopped at step 5. The Mac had run out of memory and paused Terminal, so the script never started. 0.4.1 was restored |
| 2 | 00:17 to 00:18 | `7298937e` | 21 of 22 judged steps passed. `find` was refused, as it is by the published command line |
| 3 | 00:21 | `adad58cd` | 23 of 23 passed, with the published refusal of `find` now required |

Every run used the same archive, from signed Release dry run 52708110933 at `7298937e` (sha256 `475b1633...`).
The commits after it change only this bench, a live-lane step with its test, and the release notes.

## Files

| File | What it is |
| --- | --- |
| `transcript-run1.jsonl`, `transcript-run2.jsonl`, `transcript-run3.jsonl` | Each complete run, one JSON object per step |
| `bench.py` | The driver, exactly as run the third time (sha256 `8ab83613...`) |

## Results of run 3

| Step | What was measured |
| --- | --- |
| 0 | The harness is 0.4.1's code, signed by the team. The command line is signed as `axon`, as before, and the helper as `axon-lifecycle`; neither has entitlements |
| 2 | Same `status`, `status --json`, `doctor` and `find` refusal from both command lines |
| 3 | launchd started `axon daemon install` at pid 92777, the helper was then seen at that pid, and the job exited 0. Both grants held and Calculator could be captured |
| 4 | The helper and the MCP facade answered through a link and a link to a link |
| 5 | 21 command lines run from zsh in a Terminal window all gave the expected result |
| 6 | `daemon restart`, `shutdown` (twice), `start` and bare `axon` did what they say |
| 7 | None of 1,581 privacy log lines named the command line or helper. 121 grant rows before and after, none added or removed |
| 8, 9 | The published 0.4.1 was back and identical to its backup, with the same grants |

## Running it

Over ssh as the console user of bgsrv-mac, from a checkout of the commit the archive was built from, with
Calculator and TextEdit closed. Terminal may be open; the bench adds one window to it:

```sh
mkdir -p ~/AxonBench/u318-files
cp ~/AxonBench/u302b-files/update-bench ~/AxonBench/u318-files/
# and Axon-0.4.1-macos-aarch64.zip with its .sha256, from the dry run
python3 scripts/macos-toolkit-acceptance/live/axn318/bench.py check ~/AxonBench/u318-files
python3 scripts/macos-toolkit-acceptance/live/axn318/bench.py go ~/AxonBench/u318-files
```

`check` starts and changes nothing. `go` always ends by restoring the published build. A second run needs
`~/AxonBench/u318` moved aside first.

## What each step asks

| Step | Question |
| --- | --- |
| 0 | Does the archive pass the release layout check and 0.4.1's own installer, and who signed what? |
| 1 | Is the backup identical, and can this session load launchd jobs? |
| 2 | Do the published and the new command line describe the same running daemon the same way, and get the same refusal for `find`? |
| 3 | Does 0.4.1's installer place the build, and does launchd, not this script, run `axon daemon install`? Does the helper end up at the pid launchd started? |
| 4 | Does a link, and a link to a link, reach the helper and the MCP facade? |
| 5 | Does every command that asks the daemon something work from a Terminal window? |
| 6 | Do `daemon restart`, `shutdown`, `start` and bare `axon` act on the jobs? |
| 7 | Does any privacy request macOS logged name the command line or its helper? Are the grants unchanged? |
| 8, 9 | Is the published build back, identical, with the same grants? |

`find` is expected to fail. No daemon accepts the locator it is declared to take (axn/325), so steps 2 and 5
require the published command line's refusal, word for word.

## What it leaves out

- **The menu starting the update.** The published menu asks GitHub for the latest release, so it cannot be
  pointed at an unpublished archive. `update-bench` stands in for it: the installer and update finisher of
  the v0.4.1 tag, signed by the release team, with only the download replaced. Step 0 prints its version and
  signature.
- **A change of version number.** The build is labelled 0.4.1, like the release it replaces.
