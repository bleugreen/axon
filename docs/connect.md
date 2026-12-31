# Connect your agent

Axon exposes its tools through the [Model Context Protocol](https://modelcontextprotocol.io/). Your agent launches `axon mcp`, and that small stdio process forwards tool calls to the local Axon service.

Make sure `axon status` reports that the service is running and Accessibility is granted, then register Axon with your client.

## Claude Code

```sh
claude mcp add axon -- axon mcp
```

## Codex

```sh
codex mcp add axon -- axon mcp
```

## Other MCP clients

Configure a local stdio server with `axon` as the command and `mcp` as its only argument:

```json
{
  "command": "axon",
  "args": ["mcp"]
}
```

If your client does not inherit your shell's `PATH`, use an absolute path that updates keep working. On macOS that is `.local/bin/axon` in your home directory after `install.sh`, `/opt/homebrew/bin/axon` after Homebrew, or `/Applications/Axon.app/Contents/Resources/bin/axon` if you dragged `Axon.app` into Applications. Do not use a path with a version number in it, because later updates delete old versions. [Install](install.md#updating) has the Linux and Windows paths.

After registration, ask your agent to list running apps or call `look`. Axon will return the accessibility state it can inspect. See [Tools](tool-surface.md) for the complete surface.

If you need the registration commands again, run `axon` with no arguments. Once Accessibility is trusted, setup prints them each time.
