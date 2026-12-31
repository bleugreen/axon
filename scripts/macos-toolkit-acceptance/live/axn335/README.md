# axn/335 bench: one Axon at ~/Applications/Axon.app

macOS asks about screen capture once for each path outside `/Applications`, so a folder for each version meant an alert
at each update. This bench asks whether signed builds now end at `~/Applications/Axon.app` whichever way they arrive,
keep their permissions, and raise no further alert there.

## Result

Passed on bgsrv-mac on 2026-12-31, on its first run, from `a0c2745b`: `check` 20 of 20 steps, then `go` 98 of 98, in 55
seconds. The Mac was put back exactly. `transcript-run1.jsonl` has both, one JSON object per step.

| Build | Release run | sha256 of the zip |
| --- | --- | --- |
| 0.5.0 | published | `6b50e30041621046b1189d9efa39203318563dc37083eaa139ebdcfb24c6efb9` |
| 0.5.1 | dry run 53037773335 | `25bb6a164d696dec9c813fa8dbf5e29506db982d50c7b34635703fc6991eee01` |
| 0.5.2 | dry run 53037779655 | `1897758e5fb95a37dfa07e0f70ac812358d8978e92af2f23205c84802ad43643` |

0.5.1 and 0.5.2 are `5edcf983` plus a version commit. `a0c2745b` differs from it only in `bench.py`.

- **From 0.5.0's version folder:** its own menu installed 0.5.1. launchd ran the finisher once, and it exited 0. That one
  process, 67595, was seen first as the command in the version folder and then as the one at the fixed path. The folders of
  0.4.1, 0.5.0 and 0.5.1 were removed. Ten older ones, which are not finished installs with a marker and an `Axon.app`, were left alone.
- **Every way after that ended at the fixed path**: the menu of 0.5.1, `install.sh` back to 0.5.0 from Terminal, the menu of
  that 0.5.0, and `install.sh` over ssh onto a Mac with no Axon installed by it.
- **Permissions:** both grants held, and the same 121 privacy rows were there at every stage.
- **Screen capture:** macOS recorded a capture from the fixed path at each of steps 4 to 8 and asked at none. It was not
  expected to ask, because it had captured from there six hours before. Its last alert for that path stayed at
  2026-12-31 05:39:04 UTC, from axn/320's run 3.
- **MCP clients:** the one started from 0.5.0's folder was still answered after that folder was deleted, and the one started
  through the link was still answered after its app was replaced.
- **App Management:** macOS logged no request for it, for the updater, the shell or Terminal.

Terminal was open before the run, so the bench left it open.

`bench.py` is built on `../axn320/bench.py`, whose README explains the update feed, the refusal steps (R) and what is
easy to get wrong.

## Running it

```sh
# ~/AxonBench/u335-files: these three archives, and each one's .sha256
#   Axon-0.5.0-macos-aarch64.zip   the published release
#   Axon-0.5.1-macos-aarch64.zip   the commit under test
#   Axon-0.5.2-macos-aarch64.zip   the same source
python3 scripts/macos-toolkit-acceptance/live/axn335/bench.py check ~/AxonBench/u335-files
python3 scripts/macos-toolkit-acceptance/live/axn335/bench.py go ~/AxonBench/u335-files
```

The two builds come from Release dry runs of throwaway branches: the commit under test plus what
`scripts/check-version --write` and `scripts/check-tool-surface --write` change for each version.

Run `go` over ssh as the console user of bgsrv-mac, from a checkout of the commit under test, with Calculator closed.
The Mac has to run Axon from a version folder, of any release, and have nothing at `~/Applications/Axon.app`. A second
run needs `~/AxonBench/u335/backup` moved aside first, and `transcript.jsonl` beside it, which every run adds to. `refusals` in place of `check` runs only the R steps, on any Mac;
`AXON_BENCH_DIR` names another folder for its output.

## What each step asks

| Step | Question |
| --- | --- |
| 0 | Are the archives signed, notarized release bundles, is the oldest the published 0.5.0, and is this Mac as expected? |
| R | The refusals of axn/320, by the signed 0.5.1 command line. Then, in a scratch home: does `axon update install` from a version folder place 0.5.2 at the fixed path, in a new `~/Applications` of mode 0755? Does it refuse before downloading when another app or a link is there? |
| 1 | Can the bench remove a bundle the updater placed? |
| 3 | Does the published 0.5.0 serve from its version folder, with `~/.local/bin/axon` leading to it? |
| 4 | Its own menu installs 0.5.1. Did launchd run `daemon install` from the version folder 0.5.0 made, once, to success, and did Axon end at the fixed path? Are the link moved and every finished version folder gone, with other folders left alone? |
| 5 | The menu of 0.5.1 installs 0.5.2 in place. |
| 6 | `install.sh` with 0.5.1 as the latest release: does it refuse to replace 0.5.2, naming `AXON_VERSION`? Run in Terminal with `AXON_VERSION=0.5.0`, does it go back? |
| 7 | The menu of that 0.5.0, now at the fixed path, installs 0.5.1 in place. |
| 8 | After `axon daemon uninstall` and with the app and link removed, does `install.sh` over ssh make a complete install? Did App Management refuse Axon anywhere in the run? |
| 9 | Are the installs, link and plists what they were, and is nothing left behind? |

After steps 4 to 8: both permissions held, a window captured, one daemon and one menu, no dialog but the reminder below,
the same privacy rows as at the start, and the archive's bytes at the fixed path as the only Axon the installers left.

An MCP client is started through `~/.local/bin/axon` at step 3 and kept open. Is it still answered after step 4 has
deleted the folder it runs from? A second one, started after step 4, is asked again after step 5.

`install.sh` is this checkout's, unchanged. A stand-in for `curl` gives it the bench's archives and says which release is
the latest.

`go` changes no install, job or link of Axon's before the backup is made and compared. From then on it always goes
through the restore. Start it so that losing the ssh connection does not end it, for example with `nohup`.

The restore puts nothing back until launchd says that it has none of the daemon, the menu and the updater, and none of
their processes runs. If it does not get that within about a minute, the bench ends with `NOTHING WAS RESTORED` and the
commands to restore by hand, and leaves the backup as it is.

It takes an app away from `~/Applications/Axon.app` only if it is one of the three builds, byte for byte. Anything else
there stays, and `9-nothing-left-behind` fails.

Nor is anything restored while an `install.sh` that the bench started may still be running. If one hangs, the bench stops it
after five minutes. If it cannot, it repeats `INSTALLER-STILL-RUNNING` with the process ids and waits. End those
processes, and the restore follows. Interrupting the wait instead leaves the Mac as it is and prints the
same commands.

## The screen-capture alert

`N-asked-about-capture-only-if-new` reads macOS's own record,
`~/Library/Group Containers/group.com.apple.replayd/ScreenCaptureApprovals.plist`, before and after steps 4 to 8. The
record is the user's consent, so the bench never writes it. A step passes if the record shows a capture from the fixed
path during the step, and a new alert only where macOS had no capture from that path in the last 30 days.

So at most one alert is expected for the fixed path, at step 4. bgsrv-mac captured from it in the axn/320 runs of
2026-12-30 and 31, so until 30 days pass without a capture it should raise none. The first alert for a new path was seen
at step 6 of axn/320's run 3.

## What the run does not prove

- **That a user's first move alerts exactly once.** Run 1 had `expectedToAsk` false at every step. That a new path is
  asked about once was seen in axn/320's run 3, not here.
- **App Management on every Mac.** macOS decides by who changes an app and who made it. The run covers Axon's updater,
  a shell over ssh and Terminal on one Mac, in `~/Applications`. `8-app-management-requests` lists what macOS was asked.
- **The stops and refusals of the restore.** Nothing went wrong, so they were only rehearsed, on another Mac with launchd
  simulated.
- **The real download.** `install.sh` does not reach GitHub here.
- **A Homebrew or `/Applications` copy.** Neither is touched. Rust tests cover that they stay where they are.
