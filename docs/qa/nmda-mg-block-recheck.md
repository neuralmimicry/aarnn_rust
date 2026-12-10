# NMDA Mg-block recheck before deploy (#105)

Status: **pre-registration** (written 10 Dec 2026, 23:30 UTC, before any
comparison run). Results are added below the line "Results" without changing
this section.

## Question

PR #105 (merged as 004dd323) makes the Jahr-Stevens Mg2+ block the default NMDA
gate (`NetworkConfig.aarnn_nmda_gate_model = mg_block`). Snapshots without the
field load as `mg_block`. Production still runs release 388aa55, whose gate is
the old input sigmoid (`legacy_input_sigmoid`, bit-exact with the old engine).
The PR measured open-loop activity only and asked for a closed-loop recheck of
rate-tuned results before deploy. This document is that recheck. It decides
whether the new release is rolled out.

## Comparison

- Code: aarnn_rust `origin/main` 47b4c88e (contains #105), in a separate
  worktree. The only addition is probe instrumentation (below).
- Arms: the same network, inputs, seeds and code. Only
  `aarnn_nmda_gate_model` differs, set with the probes' `--set` override in
  **both** arms (so both go through the same config round trip):
  - `legacy_input_sigmoid` (with the network's stored
    `aarnn_nmda_voltage_sensitivity`) = what production runs;
  - `mg_block` = what the new release would run.
- Build: `--release --features growth3d,morpho,superdense_executor,opencl`
  (default features include `parallel`). These are the features that change
  `Runner` stepping in the production `--all-features` build; `ui` only changes
  the default of morphology scheduling, which is pinned explicitly below.
- Run environment: `NM_DISABLE_OPENCL=1` (CPU path, as on the GPU-less
  production workers) and `NM_MORPHO_ASYNC=0` (morphology evolution runs in the
  step, so a run is a function of its seed and not of wall-clock timing; the
  same computation runs, nothing is switched off).

## Probe instrumentation added

- `examples/output_silence_probe.rs`: per-layer silent fraction (no spike in the
  measured window) and saturated fraction (>= 200 Hz), number of saturated
  output cells, number of steps with a non-finite membrane potential, the
  largest |V|, a progress line, and a streamed import of the snapshot for every
  pattern (keeps the multi-GB JSON out of memory between imports).
- `examples/growth_balance_probe.rs`: `--set key=json` config overrides (as in
  the output-silence probe), and per-report hidden and output firing rates and
  the non-finite step count.

## Check A: production shared brain (decides the deploy)

Network: a read-only copy of the production `neuralmimicry-shared-snn`
`latest.snapshot.json` (details in Results). Plasticity, growth, homeostat and
morphology as stored in the snapshot (nothing frozen or switched off).

Output-silence probe: 3 input seeds x the probe's 5 patterns (`silence`,
`uniform`, `low_half`, `high_half`, `sparse_a`, 20 Hz base rate) x 2 arms. Every
pattern starts from a fresh import. Each run is `--warmup W --steps S` with
`S = W / 4`, so the measured window is the last 20 % of the run. W is chosen
from the step cost of the hardware available, as long as the rate homeostat
(tau 1 s, warm-up 2 s) can act; the length used is reported.

Growth-balance probe: 3 input seeds x 2 arms, uniform 20 Hz input, report the
newborns per layer and per hemisphere (x < 0 left).

Pass criteria (from the brief, fixed here before data):

1. **Output never silent where legacy fires.** For every (seed, pattern), if the
   legacy output stage fires in the measured window (`output_rate_hz_mean` > 0),
   the mg_block output stage fires too.
2. **Rates.** For every pattern, the seed-mean settled rate of every hidden
   layer, and of the output stage, under mg_block is within +/-15 % of the
   legacy seed mean, or inside the legacy seed range [min, max]. (Both 0
   counts as equal.)
3. **Numerical health.** No non-finite membrane potential in any mg_block run,
   and no runaway or saturation: for every pattern and layer the mg_block
   saturated fraction (cells >= 200 Hz) exceeds legacy's by at most 0.02 (the
   tolerance the PR used), and no mg_block layer mean reaches 200 Hz.
4. **Growth balance.** The mg_block seed-mean newborn count per hidden layer,
   and the mg_block seed-mean left and right newborn counts, each lie inside the
   legacy seed range [min, max].

A passes only if all four hold.

## Check B: NAO closed loop

`scripts/qa/nao_learn_closedloop.py`, 4 seeds per arm. Primary metric: the
script's `in_reflex_pct` (time within 0.4 m of a wall, lower is better).
PASS if the mg_block mean is not worse (higher) than the legacy mean by more
than the legacy seed SD, and no run collapses (falls, `z < 0.2`, or exits
non-zero).

## Check C: VX-001 closed loop

Designed fly circuit, the replicate protocol in
`docs/connectome-explorer/drosophila.md`, 4 seeds per arm. PASS if mg_block
collapses (runs reaching food in at most 1 of 12 releases) are not more than
legacy's, and the mg_block mean releases reached lies inside the legacy seed
range.

## Check D: C. elegans depth probe

Only if time remains; synchrony and numerical health are reported.

## Verdict rule

Overall PASS only if A passes and B and C do not fail. If A passes and B/C could
not be run, the verdict is "A PASS, B/C not run".

### Amendment 1 (10 Dec, 23:50 UTC, before any comparison run)

Made after two legacy-only timing runs (input seed 99, not one of the test
seeds) and before any mg_block run. The pass criteria do not change.

- **Compute moved.** The plan was Slurm on qc00. qc00 became unreachable a few
  minutes into the build job, so everything runs on the laptop, one heavy
  process at a time (12 GB scope cap).
- **Morphology scheduling: asynchronous**, `NM_MORPHO_ASYNC=1`, not 0. The
  production `--all-features` build compiles in `ui`, which makes asynchronous
  morphology evolution the default, so this matches production. Synchronous
  evolution cost 11-16 s per call and 2.0 s per step (timing run 1); with async
  the step costs about 0.7 s (timing run 2). Async makes a run depend on
  wall-clock timing as well as on its seed. That noise is in both arms and in
  the legacy seed range.
- **Cost.** One import of the snapshot takes about 150 s and one step about
  0.7 s, so a full 3 seeds x 5 patterns x 2 arms at several simulated seconds
  is not possible in the time available (about 10 h at 1.5 s per run).
- **Reduced design.**
  - Stage 1 (required): pattern `uniform` (20 Hz on every sensory channel), 3 input
    seeds (1, 2, 3) x 2 arms, warm-up 1200 steps + measured 300 steps (1.5 s
    simulated, rates over the last 20 %). Arms run interleaved per seed.
  - Stage 2 (if time remains): pattern `sparse_a`, same design.
  - Further patterns only if time remains. The patterns not run are reported
    as not run.
- **Growth balance (criterion 4)** is measured inside the stage-1 runs, not by
  separate `growth_balance_probe` runs. The output-silence probe now also
  reports the newborns per hidden layer and per hemisphere at the end of each
  run (same rule as `growth_balance_probe`). The input is the same uniform
  20 Hz drive. In 1.5 s with `global_growth_cooldown_ms` 200, only a handful
  of cells can be born, so this is a weak test; it is reported as such.
- **Homeostat.** The snapshot carries the production set points (gain 1, tau
  1 s, synaptic budgets on). 1.5 s is about 1.5 homeostat time constants, so
  the rates are partly, not fully, settled.

---

## Results
