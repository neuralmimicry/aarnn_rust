# LLM mirror inference contract

`POST /api/llm/mirror` is a neuromorphic stimulation and inference endpoint,
not a text echo service.

Input text is projected into a deterministic bottom-hash fingerprint with a
target density of 25% (capped at 64 active sensory neurons). This prevents long
messages from saturating the sensory layer while preserving a stable,
whole-message distinction for replay.

When a network is configured, the web service injects the sensory AER frame
and then reads the network's response from the worker that owns the output
stage (`GetNetworkActivity`). Candidate `output_spike_indices` and
`output_aer_payload_hex` are taken from that actual network output.

Text decoding is optional and explicit. Configure either:

- `AARNN_LLM_OUTPUT_VOCAB_JSON`, a JSON object such as
  `{"0":"hold","1":"buy","2":"sell"}`; or
- `AARNN_LLM_OUTPUT_VOCAB_PATH`, a file containing the same object.

Only mapped output spikes produce a `network_output_decoder` candidate.
Unmapped or unavailable outputs have no reply text and `usable=false`; the
original mirrored LLM response is never returned as an AARNN answer.

## Response window

The response is the output the network emits over a window of simulation
steps after the injected frame, not one step:

- The window opens at the output owner's step once the frame has been
  accepted. It covers the next `AARNN_LLM_RESPONSE_WINDOW_STEPS` steps
  (default 20, range 1–4096). The owner's activity history holds the last
  128 steps, one frame per step, so successive reads cover every step of
  the window.
- `AARNN_LLM_INFERENCE_TIMEOUT_MS` bounds the whole read, finding the owner
  included (default 5000 ms, range 50–60000 ms). A network that steps more
  slowly than the window needs returns what the window had collected by
  then, marked incomplete.
- `output_spike_indices` lists each output neuron that fired in the window
  once, in the order it first fired. `output_step_index` is the first step
  with output. `output_aer_payload_hex` encodes those neurons as one AER
  frame.
- `stimulation.output_window` reports the window: `after_step`, `steps`,
  `observed_steps`, `missed_steps` (steps that left the history between two
  reads), `complete`, and `frames`, every non-empty output frame with its
  step. It is absent when no output owner could be read.

Sparse output layers are why the window exists. The shared network's whole
output layer emits about one spike per 40 steps, so most single steps are
empty.
The mirror used to return the first non-empty frame it found, after reads
bounded at 500 ms, and ended the exchange as soon as one read missed the
owner. A read waits for the owner's current step, which takes up to a second
on production workers. Reads are now bounded at 2 s, as `/api/activity`'s
are, and a missed read is retried until the timeout.

`POST /api/aer/infer` uses the same window and reports it as `output_window`.

## Exchange latency

While an exchange is in flight, and for the hold after it, the embodied robot
on the same network pauses (ADR-0007 decision 8), so the transport around the
output wait is kept short:

- The candidate output readers come from the orchestrator's system status.
  The list is reused for 10 s through the single-flight cache that
  `/api/activity` uses, and dropped when no candidate owns the output stage.
  Resolving it is bounded at 10 s.
- The orchestrator keeps the deployment policy, layer shapes and load-command
  fingerprint of each held checkpoint, computed once per checkpoint. Status
  calls and placement passes no longer re-parse or re-hash a checkpoint of
  several hundred MB under the cluster state lock, which delayed every RPC
  that needed the lock, spike forwarding included.
- Readers are connected while the frame is streamed, each connect bounded.
  Streaming the frame is bounded at 10 s. The output owner is found with
  overlapping reads in candidate order, and later polls read the owner
  first.

An exchange is logged as `[llm-mirror] exchange` with a `reason` when it ends
without reading an output owner (`no-output-owner`), when its window ends
incomplete (`partial-window`), when it fails (`error`), or when its phases
other than the window take a second or more (`slow`). The line carries
`window_steps`, `missed_steps`, `output_frames`, `output_spikes`,
`resolve_ms`, `send_ms`, `owner_read_ms`, `output_wait_ms` and `total_ms`.

## Memory controls

Runtime reconciliation reuses existing workspace engines rather than importing
every snapshot again on each status poll. Set
`NM_RUNTIME_MAX_LOADED_WORKSPACES` to cap resident engines; workspace creation
and restart loading fail closed once that limit is reached.
