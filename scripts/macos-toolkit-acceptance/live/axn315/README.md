# axn/315 bench: a child page answers what a full look answers

bgsrv-mac, 2026-12-29. The question was whether `look(target:)` withholds what a full look withholds when the
reason stands above the paged element, and whether paging a macOS menu still works now that the page also reads the
menu it skips. Both hold.

The daemon was the signed macOS build from Release dry run 52652957488 at `cc5a7961`, labelled 0.4.1 like the release
before it. It ran beside the published install as a temporary launchd job on its own socket, so the install was never
stopped or replaced. The commits after `cc5a7961` change only this bench and one test.

| Run | Time (PST) | Bench from | Result |
| --- | --- | --- | --- |
| 1 | 17:37 | `41c0ffec` | Menus and windows matched, but TextEdit had no page to test the main question with |
| 2 | 17:41 | `4ab6f31d` | Every step passed |

`transcript-run2.jsonl` opens with a refused start at 17:40: a GitHub runner job was active on the machine, so nothing
was launched.

## Results of run 2

| Step | What was measured |
| --- | --- |
| 3 menu-bar item | TextEdit's Format menu: 11 elements, same text as the full look |
| 4 submenu item | Format > Font: 45 elements, same text as the page of the Format menu, because a full look stops above a submenu's items |
| 6 window containers | Three pages of a TextEdit window called "Recovery code.rtf", no differences |
| 9 reason above the page | Text under a window called "Recovery code", and under a group whose help text says it, was withheld and did not name its element. "Paris", which nothing withholds, was shown |
| 10 page of a page | Still withheld when the group was paged by a name that a page gave it |
| published for comparison | The published 0.4.1 daemon printed the withheld text for the same page |

## What this did not show

- **Windows and Linux.** Their routers are covered by unit tests with fake backends only.
- **A menu that is itself the reason.** No real menu called something secret was paged. Unit tests cover it.
- **A stale handle.** Recapturing the application before a page is covered by unit tests only.
- **An ancestor renamed after the look.** A page does not notice until the next full look; see
  `docs/tool-surface.md`.
