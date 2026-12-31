# axn/320 bench: a signed build updating itself from its own menu

In 0.5.0 the menu's Check for Updates runs the Rust `axon update`. This bench asks whether a signed build's own menu
can find a newer signed build, install it and come back running it with no prompt and the same privacy rows, and
whether a tampered archive is refused with nothing changed.

## Files

| File | What it is |
| --- | --- |
| `bench.py` | The bench |
| `transcript-run3.jsonl`, `transcript-run4.jsonl` | Each complete run that passed, one JSON object per step |
| `transcript-refusals.jsonl` | `refusals` with the corrected `bench.py`, at `8006543c` |

## Results of runs 3 and 4

All 67 steps passed on bgsrv-mac on 2026-12-30 and again on 2026-12-31, and the Mac was put back exactly each time. Both
runs used the same two builds, main `2dcd47fb` plus a version commit:

| Build | Release dry run | sha256 of the zip |
| --- | --- | --- |
| 0.4.2 | 52884076187 | `dbfef5f8f8cd058abca1a3be3518291d8d30583bf62e4ec16680dad1565e0409` |
| 0.4.3 | 52883483620 | `874044546e0a9c1f05726e3335de14c8219c0a4ae3d02e70b4c7894456320752` |

- **Update:** the menu of 0.4.2 installed 0.4.3 from a version folder and in place at `~/Applications/Axon.app`. Each
  time launchd ran the finisher once, it exited 0, and the bundle was the archive's byte for byte.
- **Refusals:** the command line refused every tampered archive, and the menu refused two, with nothing changed.
- **Permissions:** both grants held, the same 121 privacy rows were there at every stage, and nothing prompted but the
  screen-capture reminder below.

Run 3 used `2dcd47fb`'s script with three corrections patched in on that Mac (sha256 `14b56885...`). Run 4 used
`bench.py` as it was at `b23df683`, which makes the same corrections in another form. axn/335 has changed it since, and
the restore it shares with axn/319: the backup now comes before step 1, and nothing is restored until launchd has let go
of Axon. axn/335's run on bgsrv-mac used the shared parts in that form. This bench's own `go` has not been run again. `refusals` alone also passed
all 15 steps on another Mac, at `8006543c`.

## What went wrong before that

All three causes were in the bench:

- **`check`:** the "ad hoc copy" updated itself. `codesign --deep` had left its command with the Developer ID signature.
- **Run 1:** the menu said "Up to Date (0.4.2)", from GitHub. The feed had been named to the wrong launchd domain.
- **Run 2:** the menu refused the wrong checksum, but Axon withheld the message from the bench (axn/332).

## What the run does not prove

- **The checksum message as the menu displays it.** Axon returned it as `<redacted: financial-data>`, because it holds a
  64-character digest. Step 4 shows that an Update Failed alert came up and that the command gave that reason in
  `~/Library/Logs/Axon/menu.err.log`. Step 4b shows that the menu displays a refusal's text, with one that has no digest.
- **App Management in `/Applications`.** Only `~/Applications` was used, and macOS logged no App Management request there.
- **An archive validly signed by another team.** There is no second certificate. The ad hoc archive is refused by the
  same check, and tests in `rust/axon-cli/src/macos` cover the rest.
- **A real Homebrew upgrade.** The same tests cover it.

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

The feed is a web server inside the script, and `AXON_UPDATE_RELEASE_URL` in the desktop session points the menu at it.
The restore clears it before it puts the installs back, and puts them back even if clearing fails. If
`9-nothing-left-behind` then fails with a `feed`, run `launchctl unsetenv AXON_UPDATE_RELEASE_URL` in a terminal on that
Mac's desktop.

## What each step asks

| Step | Question |
| --- | --- |
| 0 | Are both archives signed, notarized release bundles, and is this Mac as expected? |
| R | Does the signed 0.4.2 command line refuse a wrong checksum, a wrong version, a version that is not newer, a changed menu, a changed daemon, an ad hoc signature, a missing menu, a folder in place of an executable and another identity, each with nothing changed? Does an ad hoc copy refuse to update itself? Is a second install refused while one runs? Does it accept the real archive? |
| 1 | Can the bench remove a bundle the updater placed? Does `axon status` say that such a bundle is not running yet? |
| 3 | Does 0.4.2, installed in a version folder with `~/.local/bin/axon` leading to it, serve with its grants? |
| 4 | Does its menu refuse an archive with the wrong checksum, with an Update Failed alert, and change nothing? The reason is read in the menu or, if Axon withholds it, in the menu's error log. |
| 4b | Offered 0.4.3 as version 9.9.9, does it refuse again, and do the alert and the menu both say "The downloaded archive reports version 0.4.3, not 9.9.9. Nothing was installed."? |
| 5 | Does its menu install 0.4.3, showing progress? Did launchd run the finisher once, to success? Is the bundle byte for byte the archive's, without a quarantine attribute? Did the link follow, and is 0.4.2 still whole? |
| 6, 7 | The same for one bundle at `~/Applications/Axon.app`, replaced where it stands. The link must not move. |
| 8 | Did any logged privacy request name the command line, or App Management refuse Axon? |
| 9 | Are the installs, link and plists what they were, and is nothing left behind? |

After steps 3, 5, 6, 7 and 9: both permissions held, a window captured, one daemon and one menu, no dialog but the one
below, and the same privacy rows as at the start.

## The screen-capture reminder

macOS shows "Axon is requesting to bypass the system private window picker" at the first capture from each new path
(axn/329). In run 3:

| Step | New reminder | Why |
| --- | --- | --- |
| 3 | none | Earlier runs had captured from the 0.4.2 folder |
| 5 | one | First capture from the 0.4.3 folder |
| 6 | one | First capture from `~/Applications/Axon.app` |
| 7 | none | 0.4.3 replaced 0.4.2 at the path of step 6 |

Nobody answered them, so the transcript's `open` count is 1 at step 5 and stays at 2 from step 6 to the end. macOS then
knew all three paths, and run 4 raised none. The bench records the reminder as informational and goes
on. Any other dialog fails the run and stays on screen.

## Things that are easy to get wrong

- **`launchctl setenv` over ssh does not reach the menu.** There launchctl speaks for `user/<uid>`, and the menu is a job
  in `gui/<uid>`. `launchctl getenv` reads the same wrong domain, so it agrees with the mistake. The bench has a one-shot
  job in `gui/<uid>` run launchctl, and reads the result from `launchctl print gui/<uid>`.
- **`codesign --deep` does not sign everything.** It leaves `Contents/Resources/bin/axon` and the nested menu as they
  were, and `axon update` takes the team from the running command. The bench signs each piece by name.
- **`~/Applications`, not `/Applications`.** That Mac has a 0.3.6 Axon.app in `/Applications`, and its console user is
  not an administrator, so nothing there can be replaced. The same code replaces a bundle in either place. The 0.3.6
  copy and the other apps in `~/Applications` are compared before and after.
- **0.4.1 is pruned during the run.** An install keeps two versions, so the backup is the whole of `~/.local/lib/axon`.
- **The finished update job does not last.** If the bench misses launchd's record of it, step 5 or 7 fails: run it again.
