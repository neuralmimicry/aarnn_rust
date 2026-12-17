# NeuralMimicry AARNN plugin for Claude

Describe an experiment in plain English and run it on AARNN, NeuralMimicry's
engine for biologically detailed neural networks: neurons with somas, axons,
dendrites, boutons and synaptic gaps that grow, prune and use neuromodulators.
Work from single neurons to imported connectomes, and connect networks to
bodies in Webots, MuJoCo, Isaac, Unity or Unreal, or to a real Freenove
hexapod robot.

Every experiment is a typed document that the server validates and estimates
before anything runs. Nothing runs until you confirm the estimate. The
assistant cannot change the shared brain, take payments, or move a real robot
without your approval in the AARNN web UI.

## Install

In Claude Code:

```text
/plugin marketplace add neuralmimicry/aarnn_rust
/plugin install aarnn@neuralmimicry
```

The plugin starts a small local program, `aarnn-mcp`, that connects Claude to
AARNN. Install it from a checkout of this repository:

```bash
cargo install --path crates/aarnn-mcp
```

To try it without an AARNN installation, install with the built-in mock
engine and point the plugin at it (single cells and small labelled networks):

```bash
cargo install --path crates/aarnn-mcp --features mock
claude mcp add aarnn-mock -- aarnn-mcp --mock --stdio
```

To develop the skills, load the plugin straight from the checkout:

```bash
claude --plugin-dir integrations/claude-plugin
```

## Connect

**Local (available now).** `aarnn-mcp --stdio` forwards each tool call to an
AARNN web UI you run or can reach. Set, before starting Claude Code:

| Variable | Meaning | Default |
| --- | --- | --- |
| `NM_AARNN_API_BASE` | Address of the AARNN web UI | `http://127.0.0.1:8080` |
| `NM_AARNN_API_TOKEN_FILE` | File holding your web UI token, if it requires one | none |

Then ask Claude "Which AARNN account am I connected to?". The
connect-neuralmimicry skill checks the connection with one read-only call.

**Hosted (preview, not yet available).** A hosted endpoint under
`neuralmimicry.ai` with browser sign-in (OAuth 2.1 with PKCE, client ID
`aarnn-mcp`, scopes `aarnn:observe`, `aarnn:use`, `aarnn:control`) is planned.
Its connection file is kept in `hosted-preview/.mcp.json` and is not loaded
by the plugin. It will be switched on after a security review.

## Sign-in and data

The plugin is a client for your own AARNN account. It contains instructions
(Markdown skills) and one connection, to the `aarnn-mcp` program on your
machine. It has no hooks and runs no other programs.

| What | Where it goes |
| --- | --- |
| Sign-in | Local mode: the AARNN web UI's own authentication; the token stays in the file you name and is sent only to `NM_AARNN_API_BASE`. Hosted mode (later): NeuralMimicry's sign-in page; the plugin never asks for a password. |
| Your requests to AARNN tools | `aarnn-mcp` on your machine, then the AARNN web UI at `NM_AARNN_API_BASE`, with your account's permissions |
| Experiments and results | Your AARNN account. Runs use private copies of networks; results are kept for a limited time (7 days by default) and bounded in size. |
| Actions that spend compute or change things | Recorded with digests (no raw arguments) in NeuralMimicry's audit ledger when the server has one configured |
| The chat model | Claude, through your Claude account. The AARNN web UI's own chat uses NeuralMimicry's model gateway instead. |
| Payments | None. Credits shown are estimates; the plugin never takes payments. |

**Tokens.** Never paste tokens into the chat. The skills tell the assistant
never to print, store or log tokens or approval tokens.

**Physical robots.** A run on the real hexapod needs a fresh approval from a
person in the AARNN web UI for that exact run, on top of the robot's own
arm/disarm and emergency stop.

## Skills

| Skill | Use it to |
| --- | --- |
| connect-neuralmimicry | check or fix the connection |
| plan-experiment | turn a request into a spec, validate, estimate, confirm, run and follow it |
| single-neuron-simulation | IV, F-I, rheobase, ramps, noise and sine protocols |
| circuit-simulation | stimulate, record, lesion and modulate networks |
| parameter-scan | grid and coupled sweeps, run budgets, curves |
| import-network | bring in SONATA circuits and connectome extracts |
| explore-morphology | neuron shapes, metrics and topology classes |
| embodied-experiments | bodies in simulators and the real hexapod |
| analyse-results | explain results with numbers, extra analyses |
| logbook | keep a reproducible Markdown logbook |
| credits-and-quota | estimates, usage and limits |
| links | links to the web UI and documentation |

## Tools

The MCP server's tools, with the scope they need and their risk class (R0
read-only, R1 changes your own account, R2 disruptive, R5 physical):

| Tool | Scope | Risk | Notes |
| --- | --- | --- | --- |
| `workspace_get_default` | observe | R0 | who am I; connection check |
| `networks_list`, `network_describe` | observe | R0 | |
| `library_list`, `experiment_schema` | observe | R0 | templates, bodies, worlds, protocols, examples |
| `experiment_validate`, `experiment_estimate` | observe | R0 | run nothing |
| `experiment_form_get`, `experiment_form_validate` | observe | R0 | the web UI form |
| `experiment_form_propose` | use | R0 | JSON Patch proposal; you accept it |
| `experiment_submit` | use | R1 | needs the confirmed estimate's digest; real robot also needs an approval token |
| `experiment_status`, `experiment_list`, `experiment_results`, `experiment_summarise`, `analytics_query`, `usage_get` | observe | R0 | |
| `experiment_cancel` | use | R1 | |
| `network_inspect_sonata`, `network_import_status`, `morphology_get` | observe | R0 | |
| `network_import_sonata` | use | R1 | needs your confirmation |
| `network_create`, `network_grow`, `shared_brain_propose` | use | R1 | record proposals only |
| `runs_admin_cancel` | control | R2 | operators; needs an approval token |

Every result is marked as untrusted data for the assistant, and every tool
rejects unknown arguments.

## Versions

The plugin version matches the `aarnn-mcp` version and changes with every
skill or tool change.
