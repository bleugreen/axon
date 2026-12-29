# axn/303 bench: a signed 0.4.1 updating to a bundle with no editor

bgsrv-mac, macOS 26.6, 2026-12-28 21:25 to 21:26 PST. The question was whether the updater inside the
published 0.4.1 accepts, installs and restarts into an `Axon.app` with no nested `Axon Editor.app`.
It does.

The build was the notarized macOS artifact of Release dry run 52447233867 at `553ca495`. It was
labelled 0.4.1, the same as the release it replaced, so executables are told apart by checksum:

| Bundle | sha256 of `Contents/MacOS/Axon` |
| --- | --- |
| Published 0.4.1 | `debbb87e8e18fed1e6160cf217d91bb785dc29e37f28d46d2ae84dd2ddc74dd1` |
| Build under test | `2907febb3663f759a6a28b9d260c4ef202598d953af82f7e0a8873a4e05c0442` |

## Files

| File | What it is |
| --- | --- |
| `transcript.jsonl` | The complete run, one JSON object per step |
| `rehearse.py` | The driver, exactly as run (sha256 `64709e59...`) |
| `update-bench.swift` | The installer harness: 0.4.1's `ReleaseInstaller` and update finisher over an archive on disk. Only the download is replaced. |

The harness was compiled against `Sources/AxonClient` at tag `v0.4.1` and signed by the release team,
because the installer checks an update against the signature of the code running it. The TCC dumps are
not kept here: they list every application with a grant on that Mac, and the two were identical.

## Results

| Step | Verdict | What was measured |
| --- | --- | --- |
| 2 install | pass | 0.4.1's code verified the layout, signature and Gatekeeper status, and replaced the existing `0.4.1/` directory |
| 3 finisher | done | `daemon install` finished in 1.8 s with exit code 0 and removed its own plist |
| 4 updated | pass | Both jobs running from the new bundle, Accessibility and Screen Recording granted, a window screenshot returned, `Axon Menu.app` the only nested app |
| 5 menu, daemon running | **FAIL** (harness) | See below |
| 6 update check | pass | The menu's own check answered "Up to Date (0.4.1)" |
| 7 menu, daemon stopped | **FAIL** (harness) | See below |
| 8 menu recovers | pass | "Daemon 0.4.1: ready" again, from the same menu process |
| 9 quit | pass | The menu exited 0 and was still stopped 8 s later, with the daemon answering |
| 10 restore | pass | The published 0.4.1 back, identical to the backup, both jobs and both grants present |
| 11 TCC | pass | 120 rows before and after, none added, removed or changed |

No system dialog was open at any point the driver checked.

## The two failures

Steps 5 and 7 require the menu to be open on screen. The driver never opened it: its press answered
`semantic name not found`, because it had not made the `look` that gives a new daemon session its
names. The menu's items were still read from the running menu:

- **Daemon running:** Axon, Daemon 0.4.1: ready, Browser Automation..., Check for Updates..., Quit Axon Menu.
- **Daemon stopped:** Axon, Axon daemon not running (/tmp/axon.sock), Up to Date (0.4.1), Check Again, Quit Axon Menu.

## What this did not show

- **The new menu drawn on a screen.** Its content is proven in both states; its appearance is not.
- **The menu starting the update.** The harness made the same calls the 0.4.1 menu makes. The real menu
  was driven through an update from 0.4.0 to 0.4.1 on this Mac the same evening, not to this build.
- **A change of version number.** Both bundles were labelled 0.4.1, so the update replaced a version
  directory instead of adding one. The run has to be repeated on the real 0.5.0 candidate.

## An earlier attempt

A first run at 21:19 PST went through the sandboxed Cairn executor instead of ssh. 0.4.1's code placed
the build, then `launchctl bootstrap` failed with error 5. The restore put the files back but could not
load the jobs either, so Axon was down on the bench until `daemon install` was run over ssh a few
minutes later. `rehearse.py` now loads and unloads a harmless job before it changes anything. Run it
over ssh as the console user.
