# axn/335 bench: one Axon at ~/Applications/Axon.app

macOS asks about screen capture once for each path outside `/Applications`, so a folder for each version meant an alert
at each update. This bench asks whether signed builds now end at `~/Applications/Axon.app` whichever way they arrive,
keep their permissions, and raise no further alert there.

**Not run yet on bgsrv-mac.** It needs two signed builds of the commit under test.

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
run needs `~/AxonBench/u335/backup` moved aside first. `refusals` in place of `check` runs only the R steps, on any Mac;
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

## What a pass will not prove

- **That a user's first move alerts exactly once**, unless the Mac had no recent capture from the fixed path. The
  transcript's `expectedToAsk` says which case it was.
- **App Management on every Mac.** macOS decides by who changes an app and who made it. The run covers Axon's updater,
  a shell over ssh and Terminal. `8-app-management-requests` lists what macOS was asked, for a person to read.
- **The real download.** `install.sh` does not reach GitHub here.
- **A Homebrew or `/Applications` copy.** Neither is touched. Rust tests cover that they stay where they are.
