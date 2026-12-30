# axn/319 bench: 0.4.1 updating to a build whose installer is Rust

An update ends with launchd running the new bundle's `axon daemon install`. In 0.5.0 that command is Rust, and
it decides whether an updating user keeps a working daemon and their permissions. This bench asks that on
bgsrv-mac with a signed build, then asks whether `daemon uninstall` and `daemon install` lead back to the same
state, and whether the published 0.4.1 can be put back over what the Rust command registered.

## Files

| File | What it is |
| --- | --- |
| `bench.py` | The bench |
| `transcript-run1.jsonl`, `transcript-run2.jsonl` | Each complete run, one JSON object per step |

## Results of run 2

All 40 steps passed on 2026-12-30, with `bench.py` at `6673449d` and a signed 0.4.2 build (dry run 52799935383) of
`480b2897`, whose product code is the same.

- **Update:** launchd ran the Rust `axon daemon install` once and it exited 0. The plists changed only in their path,
  0.4.1 was kept, and older versions were pruned. The menu warned about a login item pointing elsewhere, and only then.
- **Uninstall and install:** nothing was left, then the same plists came back. Restart, shutdown, start and bare
  `axon` worked.
- **Rollback:** the published `install.sh` put the published 0.4.1 back over the Rust registration.
- **Permissions:** both grants held and the same 121 privacy rows were there at every stage. No logged privacy request
  named the command line.

## What went wrong in run 1

35 steps passed and 5 failed, with the same build. Both causes were in the bench:

- `2-start` expected the daemon to answer the moment `axon start` returned. In run 2 it recorded
  `answeringAtOnce: false` and then `answering: true`.
- The four `*-serving-no-dialog` steps were one macOS screen-capture reminder, left open. axn/329 is about users
  seeing it after every update.

## Running it

Over ssh as the console user of bgsrv-mac, from a checkout of the commit under test, with Calculator closed:

```sh
mkdir -p ~/AxonBench/u319-files
cp ~/AxonBench/u302b-files/update-bench ~/AxonBench/u319-files/
# and Axon-0.4.2-macos-aarch64.zip with its .sha256, from the dry run
python3 scripts/macos-toolkit-acceptance/live/axn319/bench.py check ~/AxonBench/u319-files
python3 scripts/macos-toolkit-acceptance/live/axn319/bench.py go ~/AxonBench/u319-files
```

`check` changes no install and no job. `go` always ends by putting back what was there. A second run needs
`~/AxonBench/u319` moved aside first. Nothing here uses Terminal, so a Force Quit window that pauses it does not
matter.

## The build

It is labelled 0.4.2 and comes from a branch that is never merged: the commit under test plus what
`scripts/check-version --write` and `scripts/check-tool-surface --write` change for that version. The axn/318
bench replaced 0.4.1 with another 0.4.1 in the same folder. With a higher version the registered path changes,
as it will for users, and the install has something to prune.

## What each step asks

| Step | Question |
| --- | --- |
| 0 | Is this Mac as expected, does 0.4.1's own installer accept the archive, and is the backup identical? |
| 1 | Did launchd run the Rust install, once, to success? Are the daemon and menu each registered once from the 0.4.2 folder, by plists that differ from 0.4.1's only in that path? Is 0.4.1 kept and an older version pruned? Does the menu warn about a login item that points elsewhere, and only then? |
| 2 | Does uninstall leave nothing, and install bring back the same plists? Do restart, shutdown, start and bare `axon` work? |
| 3 | Does the published `install.sh`, pinned to 0.4.1, leave the published bytes serving, with no 0.4.2 path in either plist? |
| 4 | From before the update to after the rollback, did any privacy request macOS logged name the command line? |
| 9 | Are the install folder, the link and both plists what they were before? |

After steps 1, 2, 3 and 9: both permissions held, a window captured, one daemon and one menu, no dialog, and the
same rows in the privacy database as at the start. A dialog that was seen fails the run even if someone closes it,
with one exception: macOS's "Axon is requesting to bypass the system private window picker" reminder is recorded as
informational. macOS remembers it by path, so every versioned install raises it once, whichever installer put it
there, and Axon holds the grant and captures the screen while it is open.

## Five things that are easy to get wrong

- **`axon start` does not wait for the daemon to answer.** When its copy is registered it loads the two jobs and
  returns, as 0.4.1's did, so the bench allows the daemon 30 seconds. `daemon install` and `daemon restart` wait up
  to 30 seconds for an answer themselves, and bare `axon` up to 5.

- **The backup is the whole of `~/.local/lib/axon`.** An install keeps the two newest versions and deletes the
  rest, so saving only the 0.4.1 folder would lose whatever else was there. The bench adds a fake `0.0.1` so that
  there is always something to prune.
- **The rollback runs without Homebrew on its `PATH`.** This Mac has a stale cask receipt, which makes
  `install.sh` stop and point at `brew upgrade`.
- **The finished update job does not last.** The menu that the install starts clears it, so the bench polls for
  launchd's record of its run count and exit code. If it misses that, step 1 fails: run it again.
- **The restore uses neither installer.** It puts the saved plists back and loads them, so that restoring cannot
  prune or rewrite anything itself.

## What it leaves out

**The reminder rule, live.** macOS did not raise the reminder in run 2, because the 0.4.2 path already had its entry
from run 1. Recording it as informational has only been rehearsed against a simulated Mac.

**Moving the `axon` link.** This Mac had no `~/.local/bin/axon` before either run, so `1-link-follows` showed only that
the update did not create one.

A person choosing **Update** in the menu. The published menu asks GitHub for the latest release and cannot be
pointed at an unpublished build. `update-bench` stands in for it: the installer and update finisher of the v0.4.1
tag, signed by the release team, with only the download replaced. The menu itself is exercised at the 0.5.0
release rehearsal.
