# Axon

Axon is a local accessibility service that gives agents a typed, composable path into running apps on macOS, Windows, and Linux. It is the connective layer between an agent's intent and an app's UI — semantic locators over coordinates, a flat set of primitive actions, and honest results, callable from an MCP client or from a script.

On macOS it runs as a background daemon inside `Axon.app`, with a menu bar app that shows its state. Windows installs the `axon-win` CLI beside a windowless `axon-win-daemon` process, while Linux uses the `axon-linux` daemon. Each exposes a small JSON-RPC command surface over local IPC and provides an MCP stdio facade for agent clients. What is proven to work where — separated into Supported, Supported with limits, and Experimental tiers — is recorded in the [cross-platform support matrix](docs/cross-platform.md#support-matrix). The core loop is:

1. look at app state
2. find an honest target
3. perform a primitive action
4. check what happened

## Quick Start

macOS or Linux:

```sh
curl -fsSL https://axn.dev/install.sh | sh
```

Windows PowerShell:

```powershell
irm https://axn.dev/install.ps1 | iex
```

The Windows install and daemon lifecycle are per-user and do not require Administrator access.

Or install on macOS with Homebrew:

```sh
brew install --cask bleugreen/tap/axon
axon
```

Then register the installed CLI with an MCP client:

```sh
claude mcp add axon -- axon mcp   # or: codex mcp add axon -- axon mcp
```

On macOS, `axon` with no arguments (or opening `Axon.app`) registers the daemon and its menu bar app to start at login, starts them, checks the socket, and requests Accessibility permission if it is missing. Approve `Axon.app` in **System Settings → Privacy & Security → Accessibility**. Once accessibility is trusted, the setup output prints the register-with-MCP commands shown above.

## Why Axon

Every desktop platform already ships a semantic description of its running apps — Accessibility on macOS, UI Automation on Windows, AT-SPI2 on Linux. These APIs expose what is actually on screen as roles, labels, values, and actions, so a button can be addressed as a button rather than a region of pixels. Axon is a small, local, open-source utility layer over that surface: one consistent tool shape across platforms, nothing gated, hosted, or proprietary. The APIs were always public; Axon is the thing that makes everything downstream easier.

A repeatable workflow is a script against the **`axon-cmd` SDK**, published for Python and TypeScript. A script calls the same tools an agent does, and it can branch, retry, and be reviewed like any other code. See [From a program](docs/embedding.md#from-a-program).

The four guarantees Axon tries to make:

- **Semantic targets, not coordinates.** Locators use AX role, label, identifier, window scope, ancestry, nearby text, action support, value signals, and weak frame tie-breakers. Point targets are an escape hatch.
- **Honest results.** Dispatch success and goal success are distinct. A click that posted but produced no UI change does not return "success."
- **Stable contracts.** The JSON-RPC socket protocol is intended as a durable shape that downstream tools can build on.
- **Local and inspectable.** The service is a local daemon with a menu bar app you can see, a status command that names what it is running, and permissions you approve.

## Documentation

- [Install](docs/install.md) — install Axon, grant permissions, and troubleshoot the local service
- [Connect your agent](docs/connect.md) — register Axon with Claude Code, Codex, or another MCP client
- [Tools](docs/tool-surface.md) — understand the tool vocabulary, target shapes, and action semantics
- [Cross-platform](docs/cross-platform.md) — see what is supported on macOS, Windows, and Linux
- [Embedding](docs/embedding.md) — script Axon with the SDK, or integrate and manage it from another product

Contributor references, design rationale, and historical records remain in [`docs/`](docs/).

## Current Shape

- signed `Axon.app` holding the Rust daemon, its menu bar app, and the bundled `axon` CLI, installed directly or via Homebrew cask
- compact app snapshots with per-snapshot handles
- opt-in embedded screenshots returned as MCP image content
- scored locator resolution over role, subrole, title, value, description, identifier, actions, window scope, nearby text, frame hints, and ancestors
- primitive actions: `click`, `type`, `keyboard`, `scroll`, `drag`, `invoke`
- `look(since:)` checks on macOS that report which window elements changed since an earlier look
- `axon-cmd` clients for Python and TypeScript, generated from the same tool surface

On macOS, a scroll with a delta posts wheel events and needs `foregroundPermitted`; a scroll with a zero delta asks the named element to bring itself into view with `AXScrollToVisible`. Drag is unavailable on macOS as of 0.4.0: the verb remains, and the daemon refuses it with a typed capability error. See [Drag Targeting and Verification](docs/issues/2026-05-12-drag-targeting-and-verification.md) for the shape it should come back in.

## Building from Source

```sh
make build
make test
make package-app
```

Packaging the macOS app needs both Swift and a Rust toolchain, because the daemon inside `Axon.app` is built with cargo. See [Releasing Axon](docs/releasing.md) for signing, notarization, and the development socket workflow.

## Contributing

Bug reports, fixture apps, and locator-quality improvements are all welcome. See [CONTRIBUTING.md](CONTRIBUTING.md) for setup and the stability contracts to be aware of.

## License

MIT — see [LICENSE](LICENSE).
