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

- **Compute moved.** The plan was Slurm on cpu-a. cpu-a became unreachable a few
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

### Amendment 2 (11 Dec, 01:05 UTC, after stage-1 seeds 1 and 2)

Stage 2 (`sparse_a`) is dropped. In its place, one exploratory pair (not part
of the verdict): `uniform`, seed 1, both arms, 4 s simulated (warm-up 3200 +
measured 800 steps). Reason: after two seeds the output stage was silent in
both mg_block runs, so the deploy question became whether the homeostat
restores it given more time, which a second 1.5 s pattern cannot answer. The
verdict uses stage 1 only, with the criteria above unchanged.

---

## Results

### Check A: production shared brain, stage 1 — FAIL

**Network.** A read-only copy of production `neuralmimicry-shared-snn`
`latest.snapshot.json`, read from the orchestrator's NFS volume (cpu-b, PVC
`aarnn-web-ui-data`).
- Written 2026-12-10 23:12:41 UTC by release 388aa55; 2,584,144,096 bytes;
  sha256 `17558fd7bdda436c3d6e707cd9418d4aaf777cabfbb7962278165290fa8ee167`.
- 32 sensory, hidden layers [3009, 6333], 16 outputs; depth 6;
  `aarnn_nmda_voltage_sensitivity` 0.04; no `aarnn_nmda_gate_model` field (so
  the new release would load it as mg_block); growth on, plasticity on, rate
  homeostat gain 1 with stored set points and synaptic budgets.
- Both hidden layers are io layers [1, 1]: sensory ingress and readout are both
  layer 1.

**Runs.** Uniform 20 Hz input, seeds 1-3, 1200 + 300 steps, laptop, one run at
a time, 3.58 GB peak RSS per run, about 17-20 min per run.

#### Pre-registered criteria

| criterion | result | numbers |
|---|---|---|
| 1. output never silent where legacy fires | **FAIL** | seed 1: legacy 2.92 Hz (14 of 16 cells), mg_block 0 Hz (0 of 16). Legacy was itself silent in the seed 2 and 3 windows; mg_block was silent in all three. |
| 2. rates within ±15 % or inside the legacy seed range | **FAIL** | L0 63.82 → 84.06 Hz (+31.7 %; legacy range 63.26-64.29). L1 2.424 → 2.822 Hz (+16.4 %; legacy range 2.340-2.508). Output 0.97 → 0 Hz, inside the legacy range [0, 2.92], so the output series passes this criterion. |
| 3. numerical health | PASS | No non-finite potential in any run. L0 saturated fraction 0.023 → 0.029 (+0.005; limit +0.02); L1 0 → 0. No layer mean at 200 Hz. |
| 4. growth balance inside the legacy seed range | **FAIL** | Newborns L0 4.33 → 2.33 (legacy 4-5); L1 2.00 → 4.00 (legacy 2-2); left hemisphere 3.33 → 6.00 (legacy 2-5); right 3.00 → 0.33 (legacy 2-4). Counts are small (1.5 s), but every mg_block seed put 0 or 1 newborn on the right. |

**Check A fails** on criteria 1, 2 and 4.

#### Rates per seed

| series | legacy s1, s2, s3 | mg_block s1, s2, s3 | legacy mean | mg_block mean | change |
|---|---|---|---|---|---|
| L0 (Hz) | 63.263, 64.290, 63.891 | 83.969, 84.112, 84.090 | 63.815 | 84.057 | +31.7 % |
| L1 (Hz) | 2.508, 2.424, 2.340 | 2.848, 2.829, 2.789 | 2.424 | 2.822 | +16.4 % |
| output (Hz) | 2.917, 0, 0 | 0, 0, 0 | 0.972 | 0 | -100 % |

#### Per-run detail

The output stage fires in rare volleys: in legacy seed 1 each of 14 cells
fired exactly once in the 0.3 s window. Spike counts in a 0.3 s window are
therefore a coarse measure. The continuous measures below move the same way in
every seed.

| arm | seed | L0 Hz | L1 Hz | out Hz (active cells) | L1 active fraction | mean input current, L1 | mean input current, output | output V max (mV) | V min (mV) | L1 time above 0 mV | `w_out` row sum, start → end | newborns L0/L1 (left/right) |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| legacy | 1 | 63.26 | 2.508 | 2.92 (14) | 0.329 | +0.695 | +0.906 | +19.0 | n/a | n/a | 75.9 → 108.2 | 4/2 (2/4) |
| legacy | 2 | 64.29 | 2.424 | 0 (0) | 0.280 | +0.748 | +0.427 | -24.4 | n/a | n/a | 75.9 → 109.4 | 4/2 (3/3) |
| legacy | 3 | 63.89 | 2.340 | 0 (0) | 0.291 | +0.947 | +0.533 | -63.6 | -108.0 | 0.06 % | 75.9 → 103.4 | 5/2 (5/2) |
| mg_block | 1 | 83.97 | 2.848 | 0 (0) | 0.191 | -0.803 | -0.590 | -67.0 | n/a | n/a | 75.9 → 79.6 | 1/4 (5/0) |
| mg_block | 2 | 84.11 | 2.829 | 0 (0) | 0.183 | -0.866 | -0.738 | -68.4 | -168.6 | 0.07 % | 75.9 → 77.5 | 3/4 (7/0) |
| mg_block | 3 | 84.09 | 2.789 | 0 (0) | 0.183 | -0.843 | -0.527 | -66.9 | -175.0 | 0.07 % | 75.9 → 79.6 | 3/4 (6/1) |

("n/a": the V-range and above-0 mV fields were added to the probe after those
runs had started; stepping is unchanged.)

What changes under mg_block at 1.5 s, in all three seeds. The 4 s pair below
shows which of these persist: the rate increase does, the output silence and
the growth skew do not.
- **Layer 0 fires about 32 % faster** (84 against 64 Hz). The PR measured
  +14 % open loop on the tenant startup config (2 x 128 hidden cells), not on
  this grown network.
- **The readout layer's mean input current turns negative** (-0.80 to -0.87
  against +0.70 to +0.95). L1 fires 16 % more in total, but from fewer cells
  (18-19 % active against 28-33 %).
- **The output stage's mean drive turns negative** (-0.53 to -0.74 against
  +0.43 to +0.91). Its potential never rises above -66.9 mV, so it cannot fire.
  Under legacy it reached +19, -24 and -64 mV.
- **Outward NMDA current is not the cause.** L1 cells spend 0.07 % of
  cell-steps above 0 mV under both gates. The negative mean current means
  inhibitory input to the readout layer outweighs excitatory input. The probe
  does not separate the two components.
- **Deeper hyperpolarisation.** The most negative potential reaches -169 and
  -175 mV under mg_block, against -108 mV under legacy.
- **The output weights do not compensate within 1.5 s.** Their row sums
  (homeostat budgets plus plasticity) grow by 36-44 % under legacy and by 2-5 %
  under mg_block.
- **Growth moves to the left hemisphere and to layer 1.** 18 of 19 mg_block
  newborns were left, against 10 of 19 under legacy. This is not seen in the
  4 s pair.

### Check A, exploratory 4 s pair (amendment 2; not part of the verdict)

`uniform`, seed 1, warm-up 3200 + measured 800 steps (rates over 3.2-4.0 s).

| arm | L0 Hz | L1 Hz | out Hz (active cells) | L1 active fraction | mean input current, L1 | mean input current, output | output V max (mV) | V min (mV) | L1 time above 0 mV | `w_out` row sum, start → end | newborns L0/L1 (left/right) | L0 saturated | non-finite |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| legacy | 62.23 | 2.536 | 0 (0) | 0.581 | +1.329 | -0.342 | -65.8 | -109.1 | 0.068 % | 75.9 → 77.3 | 10/7 (11/6) | 0.011 | 0 |
| mg_block | 82.80 (+33 %) | 3.292 (+30 %) | 1.02 (11) | 0.555 | +0.245 | +0.748 | +17.9 | -175.0 | 0.085 % | 75.9 → 87.3 | 9/9 (12/6) | 0.018 | 0 |

- **The output-stage difference reverses.** At 4 s the legacy output is silent
  (drive -0.34, V never above -65.8 mV) and the mg_block output fires (1.02 Hz,
  11 of 16 cells, drive +0.75). So the output stage under this input goes
  through slow volleys and silences under both gates. The mg_block silence at
  1.5 s was a difference in time course, not a lasting loss of output.
  - With a single seed, this does not show that mg_block fires more at 4 s.
  - It does show that the stage-1 output silence is not persistent.
- **The hemisphere skew does not persist.** Newborns are 12 left / 6 right
  under mg_block against 11 / 6 under legacy, so the stage-1 growth skew is
  not confirmed at 4 s.
- **The rate increase persists and is not absorbed.** At 4 s, L0 is still
  +33 % and L1 is +30 % above legacy. The homeostat did not bring the hidden
  rates back within 4 s.

### Checks B and C: closed loop not run; the gate is inert on both networks

**The closed-loop protocols were not run.**
- One NAO closed-loop run (`nao_learn_closedloop.py`, 800 s) took 3114 s of
  wall time on 23 Nov (`cl6_learn`). A VX-001 run (400 s of care plus 12
  releases of 36 s) is of the same order.
- 4 seeds x 2 arms of each is 16 runs, about 14 h on one machine, one at a
  time. cpu-a went down and cpu-e was withdrawn, and check A had priority.
- Verdict wording for B and C is therefore "not run". The measurement below
  shows why they cannot differ, but it does not replace the closed loop.

**What was measured instead: is the gate able to act on these networks at
all?** The output-silence probe ran each network open loop under both gates:
5 input patterns, seed 1, 1000 warm-up + 4000 measured steps.

| network (closed-loop use) | hidden / output cells | cells of an NMDA-carrying type | legacy vs mg_block, all 5 patterns |
|---|---|---|---|
| `network_nao_teach_1.json` (check B, `cl6_learn`) | 72 / 40 | none (only the 250 sensory cells, type `Sensory:tonic`, nmda_ratio 0.25) | every reported field bit-identical |
| `network_d1_mod.json` (check C, neuromodulated) | 143 / 48 | none (428 sensory cells only) | bit-identical |
| `network_d1_nonmod.json` (check C, control) | 143 / 48 | none (428 sensory cells only) | bit-identical |
| `network_gnatc.json` (check C, GNAT candidate C) | 139 / 48 | none (428 sensory cells only) | bit-identical |

- "Bit-identical" covers the per-cell output rates, the hidden-layer input
  current (nonzero and different between patterns), the output current and
  potential, the weights' row sums and the threshold state.
- Every hidden and output cell type in these networks has `nmda_ratio` 0. The
  only types with an NMDA share are `Sensory:tonic` (sensory channels, which
  receive no synaptic input) and, in the fly networks, `Growth:newborn`
  (growth is off in all of them). So neither gate has an NMDA current to act
  on, in open or in closed loop.
- This matches the PR's own open-loop result for the designed circuits
  (identical spike counts).
- Consequence: run for run, the closed loop under mg_block should reproduce
  legacy exactly. The closed-loop criteria of B and C are expected to pass
  trivially, but this was not run.

### Check D: C. elegans depth probe (open loop)

`examples/celegans_depth_probe`, `network_celegans_frozen.json` (the depth
study's default network), scripted protocol, 4000 ms, seeds 7, 11 and 13,
`--set aarnn_nmda_gate_model=...` per arm.

| depth | gate | hidden mean (Hz) | output mean (Hz) | silent / saturated hidden | synchronous frames | non-finite | V range (mV) |
|---|---|---|---|---|---|---|---|
| 5 | legacy (s 0.02) | 4.99 | 14.54 | 0.007 / 0 | 0 | 0 | -185.0 to 29.98 |
| 5 | mg_block | 5.53 (+10.8 %) | 14.45 (-0.7 %) | 0.007 / 0 | 0 | 0 | -185.0 to 29.98 |
| 3 | legacy | 4.99 | 14.54 | 0.007 / 0 | 0 | 0 | -185.0 to 29.98 |
| 3 | mg_block | 5.53 (+10.8 %) | 14.45 (-0.7 %) | 0.007 / 0 | 0 | 0 | -185.0 to 29.98 |

- The three seeds gave identical numbers: the scripted protocol is
  deterministic, so the seed changes nothing here.
- Depth 3 gave the same numbers as depth 5 for this frozen network.
- Healthy under both gates: no synchrony, no non-finite values, no saturation.
  Hidden activity is about 11 % higher under mg_block, as the PR measured
  (+10 to +13 %). The C. elegans closed loop (gait) was not run.

## Verdict

**FAIL.** Check A fails pre-registered criteria 1, 2 and 4. Criterion 2 is
the robust one: hidden rates rise 16-33 %, outside legacy's seed range, and
are not absorbed within 4 s. B and C were not run in closed loop. By the
verdict rule, the release that contains #105 should not be rolled out to the
shared brain as it stands.

| check | verdict |
|---|---|
| A. shared brain | **FAIL** (1 FAIL, 2 FAIL, 3 PASS, 4 FAIL) |
| B. NAO closed loop | not run; the gate is inert on its network |
| C. VX-001 closed loop | not run; the gate is inert on its networks |
| D. C. elegans depth probe | healthy, hidden +10.8 % (not a gate) |

How robust each failure is:
- **Criterion 2 (L0 +31.7 %, L1 +16.4 %): robust.** It decides the verdict on
  its own.
  - The three mg_block seeds and the three legacy seeds do not overlap for
    either layer.
  - The exploratory 4 s pair shows the same: L0 +33 %, L1 +30 %.
- **Criterion 4 (growth): not confirmed at 4 s.**
  - At 1.5 s, 18 of 19 mg_block newborns were left against 10 of 19 under
    legacy, and L1 got 4 in every mg_block seed against 2 in every legacy seed.
  - In the 4 s pair the split was the same under both gates (12/6 against
    11/6).
  - Counts are small (1-18 per run).
- **Criterion 1 (output silent where legacy fires): not persistent.**
  - It rests on one seed. The output stage fires in rare volleys, and legacy
    itself was silent in two of the three 0.3 s windows.
  - At 1.5 s the output drive was negative in every mg_block run and positive
    in every legacy run.
  - In the exploratory 4 s pair it reversed: legacy silent, mg_block firing.
  - The pre-registered result stands, but it should be read as a time-course
    difference, not a lasting loss of output.

What this does **not** show:
- Closed-loop behaviour with the real NAO and Gail inputs. The probe drives the
  32 sensory channels with uniform 20 Hz Bernoulli trains.
- Whether the homeostat absorbs the change over minutes. These runs cover 1.5 s
  (and 4 s for one exploratory pair, which shows no absorption yet).

Options (the user's decision; none was tried here):
- **Pin the legacy gate for the shared brain.** Deploy with
  `aarnn_nmda_gate_model: legacy_input_sigmoid` set for the shared brain, in its
  snapshot or the tenant config. #105 says that form is bit-exact with the old
  filter, so the rest of the release can ship.
- **Retune under mg_block, then recheck.** Layer 0 excitability and the
  readout-layer drive are the quantities to bring back. The PR's own list
  suggests `nmda_ratio`, `synaptic_gain` or [Mg2+].
