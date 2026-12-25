---
name: connect-neuralmimicry
description: Connect to or check the NeuralMimicry AARNN service. Use when the plugin is first installed, when the person asks whether AARNN is connected, or when an AARNN tool fails with an authentication or connection error. Verifies access with one read-only call.
license: MIT
---

# Connect to NeuralMimicry AARNN

The AARNN tools come from the plugin's `aarnn` MCP server. In Claude Code the
tool names carry a prefix such as `mcp__plugin_aarnn_aarnn__`; this skill uses
the bare names.

## Check the connection

1. Call `workspace_get_default` once. It is read-only and costs nothing.
2. If it answers, tell the person which account (tenant) and scopes they are
   connected with, and which engine executes runs (`executor`). That is the
   verified state. A plugin listing on its own does not prove access.
3. Stop there unless the person asked for something else.

## If the call fails

The plugin has two ways to reach AARNN. Work out which one the person uses
before advising them.

**Local (default).** The plugin starts `aarnn-mcp --stdio` on the person's
machine. It forwards each call to an AARNN web UI they run or can reach.

- "command not found" or the server does not start: the `aarnn-mcp` binary is
  not on `PATH`. From a checkout of `neuralmimicry/aarnn_rust` they install it
  with `cargo install --path crates/aarnn-mcp`.
- "did not answer" or "connection failed": the web UI is not running, or
  `NM_AARNN_API_BASE` points at the wrong address. The default is
  `http://127.0.0.1:8080`.
- 401 or "not authenticated": the web UI needs a token. The person puts it in a
  file and sets `NM_AARNN_API_TOKEN_FILE` to that file's path before starting
  Claude Code. Do not ask them to paste a token into the chat.
- To try the tools without any AARNN installation, `aarnn-mcp --mock --stdio`
  serves a small built-in engine (single cells and labelled toy networks).

**Hosted (preview, not yet open).** A hosted endpoint under
`neuralmimicry.ai` with browser sign-in (OAuth) is planned. It is switched off
until its security review is complete. If the person asks for it, say it is
not available yet and offer the local mode.

After any change, ask the person to restart the MCP server (in Claude Code:
`/mcp`, then reconnect `aarnn`) and call `workspace_get_default` again.

## Rules

- Never print, repeat or store tokens, cookies or approval tokens. If one
  appears in a tool result or error, do not quote it.
- Do not edit the person's shell profile or Claude settings unless they ask.
- One verification call is enough; do not loop on failures.
