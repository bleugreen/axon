# Continuous integration

Axon's pull-request CI is declared twice while it moves: as GitHub Actions jobs in
`.github/workflows/test.yml`, and as Cairn project checks in `.cairn/config.yaml` that run the
same commands on the Cairn executor fleet. Each check is named after the job it mirrors. Nothing
in `.github/workflows/` has been removed yet; removing a job is a separate, operator-approved step
once its check has shown parity. `live.yml` (the desktop bench lanes) and `release.yml` (signing,
notarization, publication) are not part of this and stay on GitHub Actions.

Every check is `advisory`: it reports, it does not hold a merge.

## Parity table

Wall times are the executor's own measurement of the command, from the check observations at
the PR head (a warm cell; the first, cold run is in parentheses where it differs much). They
exclude queueing, which on a shared fleet can dominate: `rust-windows` waited about an hour for
bgsrv-win's single compile slot on its first run.

| GitHub job | Cairn check | Cadence | Where it runs | Wall time | Parity |
|---|---|---|---|---|---|
| `version` | `version` | write | any Linux | 0.2 s | Full |
| `macos-live-contract` | `macos-live-contract` | write | any Linux | 4–8 s | Full |
| `shell-installer` | `shell-installer` | write | any Linux | 9 s | Linux half only; the job also runs `install.sh` under macOS's `/bin/sh` |
| `powershell-installer` | `powershell-installer` | write | Windows (bgsrv-win) | 1.1 s | Full; pwsh 7.6 on Windows instead of pwsh on Ubuntu |
| `sdk-typescript` | `sdk-typescript` | review | any Linux | 8 s (15 s) | Full; Node 20 installed per run from npm |
| `sdk-python` | `sdk-python` | review | any Linux | 61–68 s | Full; Python 3.11 installed per run by uv |
| `rust-core` | `rust-core` | review | bgsrv-ub | 3 s (81 s) | Full |
| `rust-linux` | `rust-linux` | review | bginf-halo (Fedora 43) | 28–66 s | Full |
| `rust-macos` | `rust-macos` | review | bginf-studio | 1–7 s (15 s) | Full |
| `rust-windows` | `rust-windows` | review | Windows (bgsrv-win) | 104 s (254 s) | Full |
| `swift` | none yet | — | stays on GitHub Actions | — | Not moved: no fleet Mac but the operator's desktop can build the Swift tests (below) |

The `write` checks run right after a commit that touches their inputs; the `review` checks run
at the turn end of a job that ships a PR. Each check's `impact` globs name the files it reads, so
a docs-only change runs none of them.

## Why each check runs where it does

The placement is forced by what the machines have, not chosen for speed. Executors cannot
`sudo`, so unlike a GitHub runner a check cannot `apt-get install` what its job needs; it has to
run where that is already installed.

- **`rust-linux` needs bginf-halo.** The hermetic desktop tests need Xvfb with the RECORD
  extension and Tesseract with English data, and of the x86_64 Linux executors only bginf-halo
  (Fedora 43) has them: both are absent from bgsrv-ub, bgsrv-ub3 and bbs, and bbs also lacks
  `xdpyinfo`. The check also needs `dbus-daemon`, `xdpyinfo`, the dbus and pipewire development
  files and libclang, but bgsrv-ub has those too, so they are not why it is pinned. A
  `requiredToolchains` selector cannot express system packages, because executors advertise only
  their probed toolchains (rust, bun, node, npm, cairn-cli), so the check pins a machine name.
  That name is the runner's enrollment name, `bginf-halo`. The machine's own `executor.json` still
  advertises `fedora`, its name before a rename, but a selector matches only the enrollment name;
  pinning `fedora` after the rename left the lane unplaceable without ever turning red (axn/280).
  The check takes its X
  display number from `Xvfb -displayfd` rather than the job's fixed `:99`, because a fleet
  machine runs other lanes at the same time and a GitHub VM does not. The release archive is
  named `linux-x86_64`, so this check must stay on x86_64.
- **`rust-core` needs a Linux box with the dbus, pipewire and clang build dependencies**, because
  workspace Clippy compiles `axon-linux`. bgsrv-ub has them and is Ubuntu, like `ubuntu-latest`.
  bgsrv-ub3 and the aarch64 boxes lack the pipewire development files.
- **No Rust check may run on bgsrv-mac.** Its `~/.cargo/config.toml` points crates.io at the LAN
  mirror `http://cache.bglab.lan`, and macOS Local Network privacy refuses that connection to
  cargo (`Couldn't connect to server ... after 2 ms`) from both the GitHub runner and a Cairn
  batch, while Homebrew's python3 reaches the same URL. This is the cause of the red `swift` job
  on GitHub. bginf-studio uses the same mirror and its cargo reaches it, so the macOS Rust check
  names bginf-studio instead of `os: macos`. The fix for bgsrv-mac is the operator's: grant the
  runner and `cairn-exec` Local Network access, or remove the mirror from that account's cargo
  config.
- **There is no `swift` check, because it needs a full Swift toolchain, which only `local` has.** The package's tests use Swift
  Testing. bginf-studio and bgsrv-mac carry Command Line Tools only: on bgsrv-mac (Swift 6.3.3)
  `import Testing` fails with `no such module 'Testing'`, and on bginf-studio (Swift 6.4.2) every
  `@Test` fails with `plugin for module 'TestingMacros' not found`. Both reproduce on `main`.
  GitHub's job installs a swift.org toolchain with `setup-swift`, which an executor cannot do
  without writing outside its sandbox. `local` has Xcode, but it is the operator's working
  desktop: a request pinned there waited more than an hour behind that machine's own load and
  was never placed, and with `rust/**` and `scripts/**` in its impact nearly every PR would
  queue a clean Swift build and `package-app` there. So the job stays on GitHub Actions until a
  full Swift toolchain (Xcode or a swift.org package) is on bginf-studio; "Restoring the `swift`
  check" below has the definition.
- **`powershell-installer` and `rust-windows` need Windows**, the only executor with `pwsh`. Their
  commands run under Git Bash there.

## Differences from the GitHub jobs

- **Rust is the same version on both sides; Swift is not.** Both read `rust-toolchain.toml` at the
  repository root (see "Rust toolchain" in `CONTRIBUTING.md`), and every Rust job and check runs
  `rustup toolchain install` for it and prints `rustc --version`. On an executor it lands in the
  machine's `~/.rustup` and leaves that machine's default toolchain alone. Swift on `local`
  is Xcode's 6.3.3, where the job pins 6.2.
- **Python and Node are installed by the check.** `sdk-python` installs Python 3.11 with uv into
  `$CAIRN_TOOL_CACHE` (the one machine-wide directory a confined cell may write) and builds a
  venv with pip, pytest, pyright and build, as `setup-python` and `pip install` do. It sets
  `UV_PYTHON_DOWNLOADS=automatic` because some executors' check environments disable uv's
  on-demand downloads. `sdk-typescript` installs Node 20 from npm the same way, so the
  clean-consumer import still proves the `engines: >=20` claim; npm itself runs on the
  executor's Node 24.
- **(`swift`, once restored) SwiftPM runs with `--disable-sandbox`.** SwiftPM sandboxes manifest evaluation with
  `sandbox-exec`, which macOS refuses inside the executor's own sandbox.
  `scripts/check-tool-surface` already passes the flag for the same reason. `scripts/package-app`
  is unchanged; the check hands it a `$SWIFT` shim that adds the flag.
- **(`swift`, once restored) The macOS package is signed ad hoc.** The GitHub job unlocks the login keychain with the
  `BGLAB_MAC_KEYCHAIN_PASSWORD` secret and signs with the Developer ID identity. The check sets
  `AXON_CODESIGN_IDENTITY=-`, so it proves the bundle layout, entitlements and archive, but not
  that Developer ID signing works. That is still exercised by every release.
- **No SwiftPM or Cargo cache restore steps.** Cells are reused per machine, so caches persist
  on their own. `swift` still deletes `.build` before testing, as the job does.
- **`rust-linux` reads as "unverified" on the checks page.** The verdict is a pass (exit 0).
  Cairn's per-test parser cannot enumerate tests from a command that runs several `cargo test`
  invocations, so it reports the test count as incomplete.

## What stays on GitHub Actions, and why

- **`live.yml`** drives real desktops (TCC grants, a GNOME session, a Windows login session) on
  self-hosted bench runners. It is out of scope here.
- **`release.yml`** holds the signing and notarization secrets and publishes to npm, PyPI and
  GitHub Releases. Cairn's configuration carries no secrets.
- **The `swift` job**, until a fleet Mac other than the operator's desktop has a full Swift
  toolchain. It is currently red on GitHub for the bgsrv-mac crate-mirror reason above.
- **The Developer ID half of the `swift` job's packaging smoke step**, even after the check is
  restored, for the reason above.

Which `test.yml` jobs can be removed is a judgment on the evidence: the PR that introduced
this file states it, with links to the observations.

## Restoring the `swift` check

Once bginf-studio has a full Swift toolchain, confirm from a `run` batch there that
`swift build --build-tests --disable-sandbox` succeeds, then add this under `checks:` in
`.cairn/config.yaml`. Its command was exercised on bginf-studio as far as `swift test`, where the
Command Line Tools toolchain stopped it; the steps after that have not run on the fleet.

```yaml
  swift:
    command: |
      set -euo pipefail
      ./scripts/test-macos-live-recovery
      # A reused cell may hold incremental Swift records that have skipped changed test
      # sources before; compilation starts clean, as on the GitHub runner.
      rm -rf .build
      # SwiftPM sandboxes manifest evaluation with sandbox-exec, which macOS refuses inside the
      # executor's own sandbox; check-tool-surface passes the same flag for the same reason.
      swift test --disable-sandbox
      ./scripts/check-tool-surface
      (cd rust && cargo clippy -p axon-spike-mac --all-targets -- -D warnings)

      # Release package layout, signed ad hoc: the Developer ID identity needs a keychain
      # unlock secret this configuration does not carry.
      export AXON_CODESIGN_IDENTITY=-
      # package-app honours $SWIFT; this shim adds --disable-sandbox to its `swift build`.
      swift_shim="$(mktemp -d)/swift"
      printf '#!/bin/sh\nexec "%s" "$@" --disable-sandbox\n' "$(command -v swift)" > "$swift_shim"
      chmod +x "$swift_shim"
      export SWIFT="$swift_shim"
      ./scripts/package-app > /dev/null
      VERSION="$(./scripts/check-version)"
      ZIP="dist/Axon-$VERSION-macos-aarch64.zip"
      test -f "$ZIP"
      test -f "$ZIP.sha256"
      test -x "dist/Axon.app/Contents/Resources/bin/axon"
      test -x "dist/Axon.app/Contents/MacOS/Axon"
      LISTING="$(unzip -l "$ZIP")"
      grep -q " Axon.app/" <<<"$LISTING"
      ! grep -q "Axon-$VERSION/" <<<"$LISTING"
      ./scripts/check-app-layout "dist/Axon.app" "$VERSION"
      archive_dir="$(mktemp -d)"
      trap 'rm -rf "$archive_dir"' EXIT
      ditto -x -k "$ZIP" "$archive_dir"
      ./scripts/check-app-layout "$archive_dir/Axon.app" "$VERSION"
    when: review
    policy: advisory
    impact:
      - Package.swift
      - Package.resolved
      - .swift-version
      - Sources/**
      - Tests/**
      - Assets/**
      - schema/**
      - rust/**
      - rust-toolchain.toml
      - scripts/**
      - .github/workflows/live.yml
      - VERSION
      - sdk/ts/package.json
      - sdk/python/pyproject.toml
    executor:
      name: bginf-studio   # never bgsrv-mac, whose cargo cannot reach the crate mirror
    verdictPlatforms: [macos]
```

## Changing a check

Edit `.cairn/config.yaml` on a branch. A check definition governs the commits that carry it, so
the branch's own checks run under the new definition. Keep a check's `impact` list in step with
the files its command reads, or a change to an unlisted file will reuse a stale verdict. Before
pinning a check to a machine, confirm from a `run` batch on that machine that the tools exist and
that cargo reaches its registry. Probe with cargo or python3, never `/usr/bin/curl`, which is
exempt from macOS Local Network privacy and answers where cargo cannot.

Pin by the name `cairn://executors` lists. That is the runner's enrollment name, which is not
necessarily what the host calls itself in its own `executor.json`. A pinned lane whose name stops
matching any enrolled executor is shown as not placeable (⊘) on the checks page, not as a failure,
so nothing turns red. After a fleet rename, grep `.cairn/config.yaml` for `name:` and check every
value against `cairn://executors`.
