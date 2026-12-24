---
name: links
description: Give the person working links to AARNN experiments, networks and documentation. Use when the person asks where to see something in the AARNN web UI or wants a link to share.
license: MIT
---

# Links

- **Local web UI.** The base address is the one the plugin forwards to
  (`NM_AARNN_API_BASE`, default `http://127.0.0.1:8080`). The experiment chat
  opens on an experiment with `<base>/?experiment=<experiment_id>`.
- **Public pages.** Product and documentation pages live under
  `https://neuralmimicry.ai`. Do not invent deeper paths; link the home page
  if unsure.
- **Source.** The engine, MCP server and these skills are in the
  `neuralmimicry/aarnn_rust` repository on GitHub.

Rules: only give links you built from tool results or the patterns above.
Never put tokens or session ids in links. Links to a local web UI work only on
the person's own machine or network; say so when they want to share one.
