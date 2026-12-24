---
name: aarnn-experiment
description: Run a plain-English AARNN experiment end to end from this repository (discover networks, write the spec, validate, estimate, get the person's confirmation, submit, poll without blocking, analyse and summarise) through the aarnn MCP tools. Use when working in aarnn_rust and someone asks to simulate, stimulate, scan or embody an AARNN network.
---

# AARNN experiment (repository skill)

This is the developer-side entry point. The customer-facing skills live in
`integrations/claude-plugin/skills/`. Read
`integrations/claude-plugin/skills/plan-experiment/SKILL.md` for the full
procedure and the spec cheat sheet next to it
(`integrations/claude-plugin/skills/plan-experiment/references/spec-cheatsheet.md`).

## Connect the tools

- Against a local web UI: `cargo install --path crates/aarnn-mcp`, run the
  web UI, then `claude --plugin-dir integrations/claude-plugin`.
- Without an engine: `cargo run -p aarnn-mcp --features mock -- --mock --stdio`
  as an MCP server (`claude mcp add aarnn-mock -- <that command>`).

## The loop

1. `workspace_get_default`, `networks_list`, `library_list` (examples),
   `experiment_schema`.
2. Write the spec from the closest example; `experiment_validate` until it
   has no errors.
3. `experiment_estimate`; show `estimate_text`; wait for an explicit yes.
4. `experiment_submit` with `confirm_estimate_digest` and an
   `idempotency_key`.
5. `experiment_status` every few seconds of conversation; never block.
6. `experiment_summarise`, `experiment_results`, `analytics_query`.

## Rules that also apply to code changes here

- Every tool and handler stays non-blocking: simulation runs go through the
  experiment service's executor (`crates/aarnn-experiment`), analysis on
  blocking threads, never on a runtime worker.
- Growth, pruning and neuromodulators stay on in every run.
- The shared brain is propose-only; real-robot runs need a human approval
  token (risk class R5) on top of the robot bridge's arm/disarm and e-stop.
- Bump `crates/aarnn-mcp` and the plugin version together when a tool or
  skill changes (`cargo test -p aarnn-mcp --features mock` checks they match).
