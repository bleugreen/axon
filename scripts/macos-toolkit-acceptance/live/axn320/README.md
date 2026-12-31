# axn/320 bench: a signed build updating itself from its own menu

In 0.5.0 the menu's Check for Updates runs the Rust `axon update`. This bench asks whether a signed build's own menu
can find a newer signed build, install it and come back running it with no prompt and the same privacy rows, and
whether a tampered archive is refused with nothing changed.

**Not run yet on bgsrv-mac.** Results go here with the transcript.

## Running it

Both builds come from Release dry runs of throwaway branches: the commit under test plus what
`scripts/check-version --write` and `scripts/check-tool-surface --write` change for 0.4.2 and for 0.4.3.

```sh
# ~/AxonBench/u320-files: Axon-0.4.2-macos-aarch64.zip, Axon-0.4.3-macos-aarch64.zip, and each one's .sha256
python3 scripts/macos-toolkit-acceptance/live/axn320/bench.py check ~/AxonBench/u320-files
python3 scripts/macos-toolkit-acceptance/live/axn320/bench.py go ~/AxonBench/u320-files
```

Run `go` over ssh as the console user of bgsrv-mac, from a checkout of the commit under test, with Calculator closed.
A second run needs `~/AxonBench/u320/backup` moved aside first. `refusals` in place of `check` runs only the R steps,
on any Mac; `AXON_BENCH_DIR` names another folder for its output.

The feed is a web server inside the script. `launchctl setenv AXON_UPDATE_RELEASE_URL` points the menu at it, and the
restore unsets it.

## What each step asks

| Step | Question |
| --- | --- |
| 0 | Are both archives signed, notarized release bundles, and is this Mac as expected? |
| R | Does the signed 0.4.2 command line refuse a wrong checksum, a wrong version, a version that is not newer, a changed menu, a changed daemon, an ad hoc signature, a missing menu, a folder in place of an executable and another identity, each with nothing changed? Does an ad hoc copy refuse to update itself? Is a second install refused while one runs? Does it accept the real archive? |
| 1 | Can the bench remove a bundle the updater placed? Does `axon status` say that such a bundle is not running yet? |
| 3 | Does 0.4.2, installed in a version folder with `~/.local/bin/axon` leading to it, serve with its grants? |
| 4 | Does its menu show the refusal of an archive with the wrong checksum, and change nothing? |
| 5 | Does its menu install 0.4.3, showing progress? Did launchd run the finisher once, to success? Is the bundle byte for byte the archive's, without a quarantine attribute? Did the link follow, and is 0.4.2 still whole? |
| 6, 7 | The same for one bundle at `~/Applications/Axon.app`, replaced where it stands. The link must not move. |
| 8 | Did any logged privacy request name the command line, or App Management refuse Axon? |
| 9 | Are the installs, link and plists what they were, and is nothing left behind? |

After steps 3, 5, 6, 7 and 9: both permissions held, a window captured, one daemon and one menu, no dialog but the one
below, and the same privacy rows as at the start.

## The screen-capture reminder

macOS shows "Axon is requesting to bypass the system private window picker" at the first capture from each new path
(axn/329). Expect it at steps **3** and **5**, and at **6** for `~/Applications/Axon.app`. Step 3 may have none, because
the axn/319 bench ran from the 0.4.2 folder. Step 7 should have none, since its path is step 6's; one there is worth
adding to axn/329. The bench records it as informational and goes on. Any other dialog fails the run and stays on screen.

## Things that are easy to get wrong

- **`~/Applications`, not `/Applications`.** That Mac has a 0.3.6 Axon.app in `/Applications`, and its console user is
  not an administrator, so nothing there can be replaced. The same code replaces a bundle in either place, but whether
  macOS's App Management treats the two alike is not measured: this bench answers it for `~/Applications` only. The
  0.3.6 copy and the other apps in `~/Applications` are compared before and after.
- **0.4.1 is pruned during the run.** An install keeps two versions, so the backup is the whole of `~/.local/lib/axon`.
- **The finished update job does not last.** If the bench misses launchd's record of it, step 5 or 7 fails: run it again.

## What it leaves out

An archive validly signed by another team, because there is no second certificate, and a real Homebrew upgrade. Both
are covered by tests in `rust/axon-cli/src/macos`.
