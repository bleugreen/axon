# axn/306 bench: change checks and process pinning through both SDKs

bgsrv-mac, 2026-12-29. The question was whether `look()` followed by `changed_since()` works from the
Python and TypeScript SDKs against a real macOS daemon, and whether a handle stays with the process it saw.
It does, in both.

The daemon was the signed macOS build from Release dry run 52607727936 at `1fdb6e57`, labelled 0.4.1 like
the release before it. It ran beside the published install as a temporary launchd job on its own socket, so
the install was never stopped or replaced.

| Run | Time (PST) | Scripts from | Result |
| --- | --- | --- | --- |
| 1 | 12:38 | `1fdb6e57`, with one fix made on the bench | The SDKs behaved as intended, but three steps failed on a wrong expectation in the scripts |
| 2 | 12:41 | `11d4119c` | Every step passed |

The commits between the two change only scripts, tests and docs, so both runs used the same build.

## Results of run 2

| Step | What was measured |
| --- | --- |
| 2 fixtures | The five look and click recordings in `sdk/fixtures/` |
| 2 look names the process | `app.processIdentifier` was 53053, the pid `pgrep` gave for Calculator |
| 3 Python, 3 TypeScript | `changed_since()` with no argument answered unchanged, and its token became the next baseline. After pressing 7, the check reported the display's new text. The handle's selector was Calculator's pid |
| 4 cleaned up | The temporary job and Calculator were gone, and the published daemon had the same pid as before |

## What went wrong in run 1

- The signing check compared a line holding each app's path, so two identical signatures looked different.
  This was fixed on the bench, and the fix is in `bench.py`.
- The scripts required `success: true` from a click. No click can read back its own effect, so the daemon
  answers `dispatchSuccess: true` and `success: false` (`docs/tool-surface.md`). They now check
  `dispatchSuccess`.

## What this did not show

- **Windows and Linux.** Neither has a change check. The pid they report in `look` is covered by a shared
  unit test only.
- **An app relaunched under a handle.** The handle is expected to fail until a new one is made.
