# axn/125 bench: the Rust-main Axon.app carrying production's grants

This directory holds the evidence from `scripts/macos-cutover-qualification` on bgsrv-mac. Each
run answers one question: whether the notarized 0.4.0 `Axon.app` can carry the 0.3.6
install's Accessibility and Screen Recording grants. In 0.4.0 the main executable is the Rust
daemon, and both versions share the identity `com.bleugreen.axon` under team `JBS95V8M7P`.
The carry must happen with no prompt and no click. The qualified run, at main `2e16c961`, is
under [Results](#results).

## Phases

| Phase | What it changes | Gates |
| --- | --- | --- |
| `carry` (Phase A) | Nothing of production's. It loads the candidate as `dev.axon.qual125.daemon` and `dev.axon.qual125.menu` on `/tmp/axon-qual125.sock`, from plists in the run directory, and ends by rehearsing Phase B's rollback. | Phase B |
| `rollback-rehearsal` | Phase A step 8 alone, bracketed by TCC dumps | nothing |
| `upgrade` (Phase B) | The real `dev.axon.daemon` registration. It installs the candidate at `~/.local/lib/axon/0.4.0/Axon.app` and runs its `daemon install`. On any failed hard gate it rolls back to 0.3.6 with no hands. | leaves the bench on 0.4.0 |

Phase B starts only when two things hold. First, `runs.jsonl` must hold a non-dry-run `carry`
at the same `--sha` with no failed verdict and a passing `5-carry`. Second, the rollback copy
verified in Phase A must still match production. It also needs either `--yes` or a typed
`upgrade` confirmation, because from step B3 until the Rust daemon is ready the thread has no
look/click bridge. On a failure, the bridge stays down until the rollback finishes. Run it only in a
window the operator approved.

## Running it

The thread stages the driver and the candidate into `/tmp` on bgsrv-mac, copies them into
`~/AxonBench/axn125` with `ditto`, and runs the driver over ssh as `dev` with a terminal for its
prompts:

```sh
cd ~/AxonBench/axn125
./macos-cutover-qualification --self-test
./macos-cutover-qualification --phase carry --candidate ./Axon.app --sha <sha> --dry-run
./macos-cutover-qualification --phase carry --candidate ./Axon.app --sha <sha>
# later, in the operator's window:
./macos-cutover-qualification --phase upgrade --candidate ./Axon.app --sha <sha>
```

For the qualified run, the thread staged the driver and the notarized candidate from Release
workflow dry run 49987220177 (publish=false), then ran `--phase carry` and `--phase upgrade` over
ssh as `dev` inside a GNU `screen -L` terminal. Neither `--self-test` nor `--dry-run` was run at
`2e16c961`, nor at `98c554d3` before it, so `runs.jsonl` holds only real runs.

`--dry-run` prints every command and socket call and runs none. It walks both of Phase B's
branches, so the rollback commands are printed beside the pass path. Its transcript is kept, but
Phase B never counts it.

To replay `rust/axon-core/fixtures/swift-user-recording-v2.yaml`, stage it beside the driver. That
fixture targets an app called `Example`, which is not on the bench, so the step is recorded as
skipped.

The driver needs only ssh and the HID hand tool (`~/AxonBench/hand`). Whenever a step needs
hands or eyes, it stops and asks. Its prompts say "Through your bridge", but the
desktop-automation bridge is no longer installed on bgsrv-mac, so every eyes or hands step is
done over ssh: a `look` or `invoke` against the daemon socket, or a click with the hand tool.
Each operator answer in a transcript says which one was used. For eyes, the thread reads
UserNotificationCenter and CoreServicesUIAgent with a `look` without a screenshot before and
after each phase, so any prompt that appears is attributed to a window of time. The driver
dismisses nothing on production's behalf. It sends
production only `health`, `look`, `invoke`, and `save`. It never sends `type`, `keyboard`, or
keyboard text, because the 0.3.6 Swift daemon crashes on keyboard text (axn/215).

Exit status: 0 when every verdict passed, 1 on any failure or abort, 3 when the only problems
are gaps (things that could not be measured, such as an unreadable system TCC database or tccd
log).

## What lands here

| Path | What it is |
| --- | --- |
| `runs.jsonl` | One line per run: phase, sha, run directory, passed and failed verdicts, gaps, exit status. Phase B reads it. |
| `rollback-verified.json` | The rollback copy Phase A verified: path, version, designated requirement, and main-executable SHA-256 |
| `relaunch-2e16c961.jsonl` | Not the driver's: the rows `scripts/macos-toolkit-acceptance/live/calculator-relaunch.py` printed against the installed 2e16c961 daemon after Phase B, one per trial (see Results) |
| `runs/<phase>-<stamp>/transcript.jsonl` | The run, one JSON object per step; verdicts read `pass`, `FAIL`, `informational`, `gap`, or `dry-run` |
| `runs/.../commands.log` | Every subprocess and socket call, with its exit or JSON-RPC error code |
| `runs/.../codesign-candidate.txt`, `codesign-production.txt` | `codesign -dvvv`, `codesign -d -r-` on the main executable, entitlements (the menu's must be empty), `spctl -a -t exec -vv`, `xcrun stapler validate` |
| `runs/.../tcc-*.tsv` | User and system `TCC.db` `access` rows, with `hex(csreq)` as the last column |
| `runs/.../tcc-*-csreq.json` | Each Axon row's code requirement, decoded with `csreq -r <blob> -t` |
| `runs/.../tcc-log-<step>.ndjson` | `log show` output for the step's window (`com.apple.TCC` and `com.apple.replayd`) |
| `calculator-swift-0.3.6.axn` | A byte-identical copy of the qualified Phase A's recording below. The macOS live lane (`.github/workflows/live.yml`) replays it on every run and fails if it is missing. |
| `runs/.../calculator-swift-0.3.6.axn` | Phase A step 1: Calculator 1 + 2 =, recorded by production's history under a private `_session` and exported with `save` |
| `runs/.../calculator-rust-recording.axn` | Phase A step 6: the candidate's own recording of the thread's hand clicks |
| `runs/.../look-calculator.png`, `look-calculator.json` | Phase A step 6: the candidate's screenshot (decoded from the response) and its look without the image |
| `runs/.../launchd/*.plist` | The exact plists the private jobs were loaded from (Phase A only; Phase B registers through `daemon install`, recorded in its transcript) |
| `runs/.../logs/` | The private jobs' stdout and stderr (Phase A only) |

## Results

### Qualified: `2e16c961603db8bceb723414cc5b9bec9eaa5540`

The qualified candidate is main `2e16c961603db8bceb723414cc5b9bec9eaa5540`, built by Release
workflow dry run 49987220177. Its main executable has SHA-256
`879eb4af954d6b747c9a73c0d8ddc70c7fc620ae90bba100f6d2a0f029d7a03e`, the `candidateMainSha256`
the two 2e16c961 `runs.jsonl` lines record. Step `0-candidate` found it signed with Developer ID `JBS95V8M7P`
(`verifies: true`), accepted by Gatekeeper as notarized, and stapled. The driver's SHA-256,
`9e18f15445c6319558f55b1f1f719d5f6424d6633ef487d4dcecedff38ffec1d` in both transcripts' `start`
records, is that of `scripts/macos-cutover-qualification` at the same commit. The driver has not
changed since `98c554d3`. The bench is bgsrv-mac on macOS 26.6, and both phases ran on
2026-12-16.

| Phase | Run | Pass | Fail | Gaps | Exit |
| --- | --- | --- | --- | --- | --- |
| A, `carry` | `carry-20261216-215943` | 25 | 0 | 0 | 0 |
| B, `upgrade` | `upgrade-20261216-220434` | 23 | 0 | 0 | 0 |

Phase A left production untouched. The Swift 0.3.6 daemon kept pid 37316, and its plist kept
SHA-256 `e484f432ea13a61e57ff5cbd4aa71bb9632bb1f89aec2527a92d6d62b9184b2a` from start to finish
(`9-production-untouched`). Step 6 replayed the recording production had exported in step 1,
and all four of its `invoke` actions succeeded. That recording is byte-identical to
`calculator-swift-0.3.6.axn` above. The rollback copy Phase A verified is the same one as at
`98c554d3`: `rollback-verified.json` changed only in `runId` and `sha`.

Phase B left the bench registered on 0.4.0. `B5-open-brings-the-menu-back` brought the quit menu
back in 33 ms, with the bundle registered, a screenshot, and `open` exiting 0.
`B5-open-with-menu-running` took 37 ms and left the menu's pid unchanged. `B5-open-fresh-daemon`
took 42 ms after launchd had relaunched a daemon killed with `kill -9`. These are the
transcript's `latencyMs` values. `B5-finder-open` is informational and was done with Finder's
File > Open on the selected bundle, not a pointer double-click. The menu came back with no dialog.
`B6-browser-consent` was skipped.

No Axon TCC row was added, removed, or changed in either phase, and no other app's row moved:
`9-tcc-carried` and `B4-tcc-carried` report empty lists. All six dumps are identical. They hold
one row more than the `98c554d3` dumps: Axon's Apple Events grant for Safari, which the thread
granted after that run (see the section on `98c554d3` below). The tccd log was read through
`sudo -n` in both phases. Steps `5-zero-interaction`, `9-zero-first-grant-prompts`, and
`B4-zero-first-grant-prompts` found no first-grant request and 0 reauthorization reminders.

All three tccd logs (`tcc-log-5.ndjson`, `tcc-log-9.ndjson`, `tcc-log-B4.ndjson`) attribute
some of Axon's requests to `processImagePath`
`/Users/dev/AxonBench/axn291/cand/Axon.app/Contents/MacOS/Axon`, which is the signed build of
the axn/291 fix branch (head `9e119324`, Release run 49982287284). That build was not running.
The requests came from the processes `5-carry` and `B4-carry` check against launchd, the
candidate (pid 40146) and the installed bundle (pid 56042). The thread measured why on the
bench with `dwarfdump --uuid` and `codesign -dvvv`. The branch build, the candidate, and the
installed bundle share the Mach-O UUID `E5895055-EB1A-3DE5-A0D3-CA7DF29F00DE`, because the squash
merge left the Rust sources identical. They are not the same file, though. They were signed
separately, so the branch build's main executable has SHA-256 `8aa7dc3f9d45a341…` and CDHash
`8351cbea297c55c56f005b2dc84a7400d2ee126f`, while the candidate and the installed bundle have
`879eb4af954d6b74…` and CDHash `823d0088e1683b75a9ad80699f9245945c28bc08`. The branch build
was unpacked on the bench about 40 minutes before this qualification. The unified log names an
image by its UUID and reports the first path it saw for that UUID.

The one system alert of the run is attributed to step 6. The bench showed no alert windows
at the Phase A baseline, because a logout earlier that day had cleared the old ones. There were
still none after step 5. One "Axon is requesting to bypass the system private window picker"
alert was present by the time step 6's hand-click prompt appeared, before any hand click and
before step 8. Nothing was added after it. So in this qualification the one alert
appeared during the candidate's own step 6 probes (the screenshot `look`, `screenText`, and the
recording), and none appeared during step 8's rollback rehearsal. The operator's answers are the record: `9-after-notification-windows`
in the carry transcript, and `2-before-notification-windows`,
`B4-after-upgrade-notification-windows`, and `B5-finder-open` in the upgrade transcript, all
reading that same single alert.

The bridge was down, so every hands or eyes step went over ssh, as described in Running it.
The upgrade transcript's menu reading lists `Leftover Axon Editor 0.1.7 at /Applications/Axon
Editor.app`. That is an old editor install on the bench, which the menu reports.

**Relaunch probe, outside the driver.** After Phase B, the thread ran
`scripts/macos-toolkit-acceptance/live/calculator-relaunch.py` against the installed 2e16c961
daemon to confirm the axn/291 fix. It restarted the daemon before each trial. `relaunch-2e16c961.jsonl`
holds its 11 rows, and all of them read `status: pass`: 5 `replay`, 5 `invoke`, and 1
`never-looked`. In every row, Calculator's `pid_before` and `pid_after` differ. For contrast, the
same probe failed on the installed `98c554d3` daemon (step 1 `operation capture failed:
application not found`) and passed every trial on the fix's signed branch build. Those rows are
in the [axn/291 messages](cairn://p/axn/291/messages), not here.

**Live lane.** GitHub records that live.yml push run
[49987190479](https://github.com/bleugreen/axon/actions/runs/49987190479) on `2e16c961`
succeeded in all four jobs: macOS, Windows, Linux, and Linux X11. The macOS job's "Capture,
resolve, act, and verify" step exits 1 unless replaying `calculator-swift-0.3.6.axn` succeeds,
and the thread read the step's `replayed …/calculator-swift-0.3.6.axn successfully` line.

**Reported by the thread, not in the committed files.** `Axon-0.4.0-macos-aarch64.zip` has
SHA-256 `b0a6846dffc1995deb89fe4580681691bf276dba4835251586bbb690b15a4958`. The Release run id
above is also the thread's report. One oddity went unexplained. The first
`codesign --verify --deep --strict` of the freshly unpacked bundle, run immediately after
`ditto -x`, exited non-zero with `No such process`. Three repeats a few seconds later passed, and
so did every later check, including the driver's `0-candidate` (`verifies: true`), `spctl`,
and `stapler`. The thread did not find the cause.

### Superseded: `98c554d3`

Main `98c554d3dbbe7f2252709bbbd630cd6dc5ce7620` qualified first. After it did, axn/291 found that
replay and name-addressed `invoke` answered `application not found` once an app the daemon had
observed was relaunched. The fix landed on main, so the release commit moved to `2e16c961`, and
the qualification above was run again from scratch.

It was built by Release workflow dry run 49268432911: `Axon-0.4.0-macos-aarch64.zip` with SHA-256
`7e6cafe829c0038ce3f2c3305397aed48d6c4b47d94e4903609a6aafd3c6f2d3`, whose main executable has
SHA-256 `eb805928d922aaaed28680c8d3c3e43d80a0b55cdaa202e0b5bdad85a535558b`. It was signed with
Developer ID `JBS95V8M7P`, notarized, and stapled, and run with the same driver,
`9e18f15445c6319558f55b1f1f719d5f6424d6633ef487d4dcecedff38ffec1d`. Both phases ran on bgsrv-mac
on 2026-12-16.

| Phase | Run | Pass | Fail | Gaps | Exit |
| --- | --- | --- | --- | --- | --- |
| A, `carry` | `carry-20261216-184152` | 25 | 0 | 0 | 0 |
| B, `upgrade` | `upgrade-20261216-185325` | 23 | 0 | 0 | 0 |

Phase A left production untouched (`9-production-untouched`, same plist SHA-256 as above), and
step 6's replay of production's recording succeeded on all four `invoke` actions.

Phase B left the bench registered on 0.4.0. The checks axn/285 added all passed.
`B5-open-brings-the-menu-back` brought the quit menu back in 46 ms, with the bundle registered,
a screenshot, and `open` exiting 0. `B5-open-with-menu-running` took 45 ms and left the menu's pid
unchanged. `B5-open-fresh-daemon` took 49 ms after launchd had relaunched a daemon killed with
`kill -9`. `B5-finder-open` is informational and was not done with a pointer double-click.
It used Finder's File > Open on the selected bundle, and the menu came back with no dialog.

No Axon TCC row was added, removed, or changed in either phase, and no other app's row moved.
All six dumps are identical. The tccd log was read through `sudo -n` in both phases. It showed
no first-grant request and no reauthorization reminder.

One result is informational. A new "Axon is requesting to bypass the system private window
picker" alert appeared during Phase A, between the notification reading after step 5 and the one
after step 9, so during steps 6 to 8. The picker alerts went from 3 to 4, beside a "Messages quit
unexpectedly" alert that predated the run. Phase B added none. These readings were `look`
without screenshots, so the operator's text in each transcript is the record. The `2e16c961` run,
which started from a screen with no alerts, narrowed this to step 6.

The earlier candidate, `b5a21f14`, passed Phase A 25 of 25 but failed Phase B on
`B5-open-brings-the-menu-back`, with 20 passing and 1 failing. Once the menu had been quit,
opening `Axon.app` did not bring it back. axn/285 fixed that, and `98c554d3` was requalified from
scratch. The earlier runs' directories are not committed.

### Measured on `98c554d3` after its run, outside the driver

The cross-platform thread measured these on the bench after the `98c554d3` Phase B, on the
installed 0.4.0. They were not measured again on `2e16c961`, and no transcript here records them.

- Safari Automation consent was granted through the menu's Browser Automation item. After that,
  `tabs` answered in 63 to 78 ms and `windows` in 233 to 398 ms.
- An AppleScript `quit` sent to the daemon returns -1708, and the daemon keeps serving.
- Logout: at 19:12:35 PST, loginwindow's `kAEReallyLogOut`, the request that skips the
  confirmation dialog, completed within 5 s. loginwindow logged adding Axon to its quit list and
  sending it a quit event, and logged no interrupted logout. The Apple menu's Log Out, with its
  confirmation dialog, was not exercised. The loginwindow log stays on the bench because it lists
  every running app.
- At the next login, `dev.axon.daemon` and `dev.axon.menu` were both running with `runs = 1`.
  Health was ready with Accessibility and Screen Recording granted, and no alert was on screen.

### Withheld

The GNU `screen -L` captures of the operator's terminal (`screenlog-carry.0`,
`screenlog-upgrade.0`) of both qualified commits are not committed. They repeat
`transcript.jsonl` with terminal control sequences. All they add is the shell prompt and a
`DRIVER-EXIT=0` echo of the exit status the summaries already record. The upgrade capture also
prints the Phase A run record under `B0-phase-a-passed`, which is `runs.jsonl` line 3. The
bench's `runs.jsonl` lines 1 to 6 are also withheld. They belong to earlier candidates whose run
directories are not committed, and this file's four lines are the bench's lines 7 to 10.

## How the verdicts are decided

**Carry** (`5-carry`, `B4-carry`). Health on the socket must report backend `rust-axon-mac`, the
installed main executable as `executablePath`, the same pid as `launchctl print`, version 0.4.0,
`shellContract` 1, and Accessibility and Screen Recording both granted. Every capability must be
usable except `observeChanges`, which axon-mac honestly reports as not implemented. Nothing may be
clicked between bootstrap and the verdict.

**TCC rows** (`9-tcc-carried`, `B4-tcc-carried`). Rows are compared by identity: database,
service, client, client type, and target. Rows that already existed are ignored, including
sshd-keygen-wrapper's path-keyed row, which `tccutil` cannot remove. A row is Axon's when its
client is `com.bleugreen.axon`, `com.bleugreen.axon.menu`, the editor's identifier, or a path
inside a candidate, production, or rollback bundle. An Axon row that is added or removed fails
the verdict. So does an Axon row whose `auth_value` or `csreq` changed. Rows that belong to
other apps and moved are a gap: they are reported, but they do not fail the carry.

**Prompts** (`5-zero-interaction`, `9-zero-first-grant-prompts`, `B4-zero-first-grant-prompts`).
tccd lines that share a `msgID` are joined into one request, then classified:

| Classification | Meaning | Effect |
| --- | --- | --- |
| first-grant | A prompt, or a real (non-preflight) request, for a service Axon does not already hold | FAIL |
| reauthorization-reminder | macOS 15+'s periodic "is requesting to bypass the system private window picker" reminder, or a Screen Recording prompt for an identity that already holds the grant | Informational, recorded with its timestamp |
| allowed-request, preflight | A request that cannot show a dialog | Counted |

The set of services Axon already holds comes from the TCC dump taken before the run, together
with production's health. Health matters when the system database cannot be read over ssh. If
`log show` cannot be read either, that is a gap, and the verdict then rests on the
notification windows the thread reads.

**Launcher safety.** Before the driver bootstraps anything, it checks every plist it wrote.
A plist that launches `com.bleugreen.axon`'s main executable must carry
`AXON_DAEMON_MANAGED_BY_LAUNCHD=1` or `serve`. Without either, the Rust main would run the
bundle's own `axon start`. The check treats an unreadable bundle identifier as Axon's. The menu
plist mirrors the one `daemon install` writes, with only `AXON_SOCKET_PATH` set, and the check
passes it because its executable is the nested `com.bleugreen.axon.menu`.

## Known limits

- **The unified-log scans need an administrator account.** Measured on bgsrv-mac on 2026-11-04:
  the console user `dev` is not an administrator, so every `tcc_log_scan` reports the gap
  `tcc-log-unreadable` with `log: Could not open local log store: Operation not permitted`.
  The TCC database diff is unaffected. Run the scan window's
  `log show --predicate 'subsystem == "com.apple.TCC"'` from an administrator account at the
  console, or accept the gap. The driver now retries a refused `log show` as the identical
  `sudo -n` command, which needs a sudoers rule allowing `dev` to run `/usr/bin/log show` with
  no password. The 2026-12-16 runs of `98c554d3` and `2e16c961` read the tccd log that way
  (`logRoute: "sudo"`), and all four phases reported 0 gaps.

- **The rollback's last step is not rehearsed.** The rehearsal does load the 0.3.6 copy under
  the private label and verifies that its grants carry. What it does not run is the 0.3.6 CLI's
  own `daemon install`, because that command hardcodes `dev.axon.daemon` and can't run beside
  production. It is the command every 0.3.x install already ran.
- **A rollback registers production from the copy.** After a Phase B rollback, production
  runs from `~/AxonBench/axn125/rollback/Axon.app`, not from where 0.3.6 was installed before.
- **Calculator's key names are matched against a list.** The driver accepts "Add" or "+", and
  "Equals" or "=", among others. If macOS 26.6 names the keys differently, step 1 fails and
  records the names it did see.
