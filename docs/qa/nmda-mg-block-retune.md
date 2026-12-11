# NMDA Mg-block retune of every network (#105 follow-up)

Status: **pre-registration** (written 11 Dec 2026, 08:05 UTC, before any
comparison run). Results go below the line "Results" without changing this
section; later changes to the design are added as labelled amendments, as in
`docs/qa/nmda-mg-block-recheck.md` (#123).

## Question

#105 made the Jahr-Stevens Mg2+ block the default NMDA gate. The pre-deploy
recheck (#123) failed it on the production shared brain: hidden rates rose
16-33 % above legacy and stayed there for 4 s, the readout drive turned
negative early, and growth shifted at 1.5 s. The owner decided (11 Dec 2026)
to keep the Mg2+ block and retune every network for it with biologically
meaningful parameters, [Mg2+] kept physiological, nothing switched off, and
growth (on for every network; C. elegans capped at 302) taken into account.

This document fixes, before any comparison run, how the retune is fitted,
which networks are checked, the pass criteria and the verdict rule. It
decides whether the release that contains #105 can be rolled out together
with the retune.

## The retune (method, fixed here; one constant is fitted below)

- **What changes.** Each cell type's NMDA ratio (`nmda_ratio`, the NMDA
  share of its glutamatergic conductance: its synapses' NMDA/AMPA receptor
  ratio), and the network default's. Nothing else: [Mg2+] (1 mM), the block's
  slope (0.062 per mV) and reversal (0 mV), the AMPA/NMDA/GABA time constants,
  synaptic gains, weights, thresholds and homeostatic state are unchanged.
- **Rule.** For each type, the new ratio makes one presynaptic event carry the
  same glutamatergic charge under the Mg2+ block as it carried under the
  legacy gate, `(1 - r) tau_AMPA + r g tau_NMDA`, with `g` each gate's mean
  factor over the type's operating band (`src/aarnn/nmda_retune.rs`).
- **Operating band.** From `D` mV below the type's resting potential to the
  potential where it starts to fire (spiking types: the two fixed points of
  its Izhikevich equation at its tonic current) or releases half-maximally
  (graded types). `D` is one constant for all networks and types.
- **Where it runs.** At load: a snapshot or configuration without the
  `aarnn_nmda_gate_model` field was tuned under the legacy gate with its
  stored sensitivity. It is converted once (new ratios, gate set to
  `mg_block`); the next save writes the field. A configuration that names its
  gate is never converted.

### Fit phase (not part of the verdict)

- **Only `D` is fitted**, on the production shared brain, pattern `uniform`
  (20 Hz), input **seed 99**, which is not a test seed, at the stage-1 length
  (1200 + 300 steps). No test seed and no other network is used in the fit.
- Runs: legacy seed 99 (with the per-type operating-point instrumentation
  below), then at most four candidate values of `D` in [0, 40] mV, chosen from
  the measured voltage distributions and the trajectory replay. The chosen
  `D` is the candidate whose seed-99 L0 and L1 rates are closest to legacy
  seed 99 (smallest sum of squared relative errors).
- The fitted `D`, the candidates' numbers and the commit that freezes the
  code are recorded in "Fit record" below **before any validation run**.
- The functional form may be revised once in the fit phase if the data show
  the band is the wrong shape (still fitted on seed 99 only); the revision
  and its reason go into the fit record.
- If no candidate brings both layers within +/-15 % on seed 99, the fit
  record says so and validation runs with the best candidate.

### Instrumentation

`examples/output_silence_probe.rs` reports, per population and cell type,
over the measured window: the time-sampled membrane-potential histogram the
NMDA gate sees, the mean AMPA/NMDA/GABA states, both gates' mean factors, and
a replay of the run's own NMDA input through both gates on the same voltage
trajectory (the current ratio is the NMDA scale that would make the block
carry the legacy current on that trajectory). New flags: `--no-nmda-migration`
(load a legacy-tuned network with its stored ratios) and `--nmda-ratios FILE`
(set per-type ratios, used only for fit candidates). `--set` and
`--nmda-ratios` now also re-resolve per-cell biology from the cell types.

## Arms

Same network, inputs, seeds, code and build in both arms.
- **legacy**: `--no-nmda-migration --set aarnn_nmda_gate_model="legacy_input_sigmoid"`:
  the stored ratios under the legacy gate, i.e. what production (388aa55)
  runs; the same arm as #123's legacy arm.
- **retuned**: the network loaded as the new release loads it: the
  conversion runs and the gate is the Mg2+ block.

Build: `--release --features growth3d,morpho,superdense_executor,opencl`. Run
environment as #123 amendment 1: `NM_DISABLE_OPENCL=1 NM_MORPHO_ASYNC=1`.
Laptop only, at most two probe processes at a time (one while compiling),
each under a 6 GB memory scope.

## Checks

### Check A: production shared brain (decides the deploy)

A fresh read-only copy of production `neuralmimicry-shared-snn`
`latest.snapshot.json` (written by 388aa55; size and sha256 in Results). It
is newer than #123's copy, so legacy is measured again, not reused.

- **Stage 1 (required):** pattern `uniform` (20 Hz on every sensory
  channel), seeds 1, 2, 3 x 2 arms, warm-up 1200 + measured 300 steps, as
  #123 amendment 1.
- **Stage 2 (if time remains):** pattern `sparse_a`, same design. It counts
  in the verdict only if all six runs complete.
- **Exploratory (not part of the verdict):** `uniform`, seed 1, 3200 + 800
  steps (4 s), both arms.

Pass criteria, #123's four, unchanged (per pattern):
1. **Output never silent where legacy fires.** For every seed, if the legacy
   output stage fires in the measured window (`output_rate_hz_mean` > 0), the
   retuned output stage fires too.
2. **Rates.** The seed-mean rate of every hidden layer and of the output stage
   under the retune is within +/-15 % of the legacy seed mean, or inside the
   legacy seed range [min, max] (both 0 counts as equal).
3. **Numerical health.** No non-finite membrane potential in any retuned run;
   per layer the retuned saturated fraction (cells >= 200 Hz) exceeds
   legacy's by at most 0.02; no retuned layer mean reaches 200 Hz.
4. **Growth balance.** The retuned seed-mean newborn count per hidden layer,
   and the retuned seed-mean left and right newborn counts, each lie inside
   the legacy seed range [min, max].

A passes only if all four hold for every pattern that counts.

### Check B: C. elegans

`examples/celegans_depth_probe`, scripted protocol, 4000 ms, seeds 7, 11, 13
(the protocol is deterministic; three seeds confirm it), depths 5 and 3, on
- `network_celegans_frozen.json` (the depth study's network, #123 check D), and
- `network_celegans_webots.json` (the Webots fleet's `celegans_0`).

Criteria per network and depth: hidden and output mean rates within +/-15 %
of legacy (seed means); no non-finite potential; no synchronous frames where
legacy has none; silent and saturated hidden fractions each within +0.02 of
legacy. The closed-loop gait (`scripts/qa/probe_celegans_mujoco_behaviour.py`)
is run only if time remains, as supporting evidence outside the verdict.

### Check C: designed circuits with growth on

`network_nao_teach_1.json` (NAO closed-loop learner), `network_d1_mod.json`,
`network_d1_nonmod.json`, `network_gnatc.json` (VX-001). Their hidden and
output types carry no NMDA; `Growth:newborn` (graded, ratio 0.25) does, so
newborns make them gate-sensitive. Both arms run with
`--set growth_enabled=true` (growth is on for every network but C. elegans).
Output-silence probe, all five patterns, seeds 1, 2, 3, warm-up 1000 +
measured 4000 steps. Criteria 1-4 as in A, per pattern (newborn counts per
layer only; these circuits have one hidden layer and no hemispheres). Also
reported: the newborns' NMDA type, the step of the first newborn, and whether
the arms are bit-identical when no NMDA-carrying cell has been born.

### Check D: the other networks the platform ships

Webots fleet networks (swarmhpc #349): `nao_0` (`network_nao.json`),
`zebrafish_0` (`network_zebrafish.json`), `drosophila_banc_0` and
`drosophila_fafb_0` (`network_drosophila_banc.json`,
`network_drosophila_fafb.json`); `celegans_0` is in B. Output-silence probe,
`uniform` 20 Hz, seeds 1, 2, 3 x 2 arms, warm-up W + measured W/4 steps, W
chosen from the step cost and stated with the results (at least 1000 for the
small networks). Criteria 1-4 as in A. If time does not allow three seeds for
the two fly connectomes, they run with seed 1 only (criterion 2 then uses
+/-15 % alone) or are reported as not run.

### Not affected

A network is **not affected** if no cell that receives synaptic input has an
NMDA ratio above 0 and growth cannot add one. Evidence: its inventory row,
plus, where a probe ran, bit-identical output in both arms.

## Verdict rule

Each network is reported as **retuned + passed** (all its criteria hold),
**retuned + failed** (any criterion fails; the failures are listed) or **not
affected** (with evidence). The release containing #105 is recommended for
deploy, with the conversion in the same release, only if A passes and no
network that ran fails. Networks that could not be run are listed as not run.

---

## Fit record

Written 11 Dec 2026, 10:25 UTC, after the fit phase and before any
validation run. Runs: production shared brain copy (below), pattern `uniform`
20 Hz, input seed 99, 1200 + 300 steps, one process per run under a 6 GB
scope, `NM_DISABLE_OPENCL=1 NM_MORPHO_ASYNC=1`, `RAYON_NUM_THREADS=6`. Raw
outputs: `nmda-mg-block-retune/fit/`. The candidates were run as fixed
per-type ratio files (`--no-nmda-migration --set aarnn_nmda_gate_model="mg_block"
--nmda-ratios FILE`, written by `scripts/nmda_retune_model.py`, the Python
replica of the closed form), so the fit does not depend on the conversion
code; the legacy arm is the pre-registered one. Probe binary sha256
`c67d06f0574e4bd1...` (built from the tree of `c2faae60` before its last
two edits, which touch only configs that omit fields and the profile path).

**Legacy operating point (seed 99).** Hidden rates L0 61.69 Hz, L1 2.13 Hz,
output 0 Hz. Membrane potentials sit mostly at or below rest, not across
the rest-to-threshold band the closed form averages over: L0 pyramidal
types have interquartile ranges of about -78 to -66 mV (L5 -77 to -55),
L0 PV/Interneuron -65 to -44 mV with spike excursions to near 0 mV, L1 types
-70 to -66 mV. Time-mean gate factors: legacy/block 0.84-0.91 in L0,
0.76-0.79 in L1 (the closed form's band at D = 0 gives 0.69); replaying the
run's own NMDA input through both gates on its voltage trajectory gives a
legacy/block current ratio of 0.83-0.89 (L0) and 0.79-0.86 (L1). Charge
matched on these time-mean factors would need ratios of about 0.20-0.22 (L0)
and 0.18-0.19 (L1), above anything the pre-registered form reaches in
D in [0, 40] (0.164-0.188).

**Form revision (the one allowed).** Because of that, one candidate used a
revised band, from D below rest up to rest (form C), which matches those
time-mean factors (D = 10: ratio 0.206; LTS 0.188). It was the worst
candidate, and the revision is rejected: the pre-registered form stays.

**Candidates** (ratio = the regular-spiking types' value; LTS differs in the
fourth decimal under form A):

| Candidate | Ratio | L0 Hz (vs legacy) | L1 Hz (vs legacy) | Sum of squared rel. errors | L0 saturated | Newborns L0/L1 (L/R) |
|---|---|---|---|---|---|---|
| legacy | 0.25 under legacy gate | 61.69 | 2.127 | - | 0.0187 | 1/6 (6/1) |
| form A, D = 40 | 0.1880 | 67.56 (+9.5 %) | 2.283 (+7.4 %) | 0.0144 | 0.0019 | 4/3 (4/3) |
| form C, D = 10 | 0.2057 | 70.16 (+13.7 %) | 2.437 (+14.6 %) | 0.0401 | 0.0054 | 3/4 (5/2) |
| **form A, D = 0** | **0.1643** | **63.14 (+2.3 %)** | **2.342 (+10.1 %)** | **0.0108** | 0.0000 | 1/5 (5/1) |
| form A, D = 10 | 0.1719 | 63.93 (+3.6 %) | 2.649 (+24.6 %) | 0.0616 | 0.0010 | 1/4 (4/1) |

No run had a non-finite potential; output was 0 Hz in every arm (as in
legacy). L0 rises monotonically with the ratio; L1 (2 Hz, most cells
silent) does not (D = 0: +10 %, D = 10: +25 %, D = 40: +7 %), so on one seed
its differences of this size are within its noise.

**Chosen: form A, D = 0** (band from the resting potential to the spike or
half-release threshold), the smallest sum of squared relative errors. This
is the value already in `OPERATING_BAND_BELOW_REST_MV`; no code change
follows from the fit. Why the near-threshold band, not the time-mean, is the
right weighting: the block acts on the NMDA conductance every step, so its
current grows as summed EPSPs carry the cell toward threshold (the
regenerative NMDA boost), whereas the legacy gate fixed each deposit's share
on arrival. Equal mean charge therefore fires the cell more under the block;
matching the charge where firing is decided reproduces legacy firing.

Retuned ratios at D = 0 (closed form, `src/aarnn/nmda_retune.rs`): s = 0.04
(shared brain, human profile) 0.1643 (LTS 0.1644); s = 0.02 (C. elegans and
designed circuits) 0.2203; s = 0.025 (zebrafish) 0.2056; s = 0.03
(Drosophila) 0.1913; s = 0.06 (NAO fleet network) 0.1173.

The code that the validation runs use is frozen at `b401f726` (conversion,
profiles, probes; the record is committed on top of it). Binary hashes are
given in Results.

---

## Results

**Outcome (11 Dec 2026, 13:20 UTC): Check A failed, so the release is not
recommended.** The shared brain fails criterion 1 on one seed: a single output
spike under legacy, none under the retune, with the drive into the output
stage 85-90 % lower in every seed. L0 (+2.2 %) and L1 (+8.7 %) are
restored, against +32 % and +16 % unconverted.
- C. elegans (B) and the designed circuits (C) pass.
- `nao_0` and `zebrafish_0` (D) fail. The owner has accepted both as known
  failures, to be retuned separately.
- The fly connectomes were not run.
- See [Verdicts](#verdicts) for the full table and the next iteration.

Runs: 11 Dec 2026, 10:26 UTC onwards, laptop, at most two probe processes at
a time, each under a 6 GB memory scope (4 GB for the C. elegans probe).
Code `b401f726`. Binaries (sha256): `output_silence_probe` `bed6cbea...`,
`celegans_depth_probe` `6d22ca15...`, `nmda_retune_configs` `ee099dea...`.
Shared brain: read-only copy of production `latest.snapshot.json` (2 760 063 999
bytes, written 07:48 UTC by 388aa55, sha256 `b373f6aa50f74fe2...`), legacy
sensitivity 0.04, no gate field, 25 cell types all at ratio 0.25, growth and
plasticity on.

### Inventory

| Network | Source | Legacy s (/mV) | NMDA-carrying cells | Growth adds NMDA cells | Treatment |
|---|---|---|---|---|---|
| Shared brain `neuralmimicry-shared-snn` | production orchestrator store on qc01: snapshot by 388aa55 and the workspace manifest's engine spec | 0.04 | all 25 types (hidden and output), ratio 0.25 | yes (growth on; newborns take laminar types) | converted at load, both snapshot and manifest; ratio 0.1643 (LTS 0.1644) |
| Tenant startup template (`aarnn-startup-network` ConfigMap, swarmhpc `continuum_tenant_aarnn_startup_*`) | bare config, used only when a workspace has no snapshot | not stated; `NetworkConfig::default()` (human profile) gives 0.04 | default biology and the 25 default types | yes | converted at load from the legacy defaults: 0.1643 |
| Fleet `nao_0` | `network_nao.json` (swarmhpc #349 pin d98e16...) | 0.06 | Pyramidal, Sensory, Interneuron, Motor, Neuromodulatory, 0.25 | yes (max 874) | converted at load: 0.1173 |
| Fleet `celegans_0` | `network_celegans_webots.json` (pin 12731f...) | 0.02 | 23 connectome types incl. muscles, 0.25 | no (growth off in the file; 302 + I/O cap) | converted at load: 0.2203 |
| Fleet `zebrafish_0` | `network_zebrafish.json` (pin 2baa2d...) | 0.025 | Sensory, Interneuron, Motor, 0.25 | yes (max 2032) | converted at load: 0.2056 |
| Fleet `drosophila_banc_0`, `drosophila_fafb_0` | `network_drosophila_banc.json`, `_fafb.json` | 0.03 | Sensory, Interneuron, Motor, Neuromodulatory, 0.25 | yes (max 20466) | converted at load: 0.1913 |
| C. elegans depth-study network | `network_celegans_frozen.json` | 0.02 | all types, 0.25 | no | converted at load: 0.2203 |
| Designed circuits (NAO learner `nao_teach_1`, VX-001 `d1_mod`/`d1_nonmod`/`gnatc`, the Webots designs) | `network_*.json`, `webots_world/configs/*` | 0.02 | only `Sensory:tonic` (no synaptic input) and, with growth on, the newborns (`Growth:newborn` or the network default), 0.25 | yes, when growth is on | converted at load: 0.2203; designed types (ratio 0) untouched |
| Repo configs | `config.json`, `nao_config.json`, 42 `webots_world/configs/*.json` | 0.02-0.06 | profile types, 0.25 | per file | explicit retuned ratios and `"aarnn_nmda_gate_model": "mg_block"` written (they reload unchanged) |
| `nao_network.json` (tracked) | April 2026 build, 58 sensory channels | 0.2 | 4 types, 0.25 | yes | **retired** (removed): stale against the current NAO contract (250/40); its 0.2/mV gate would convert to ratio 0; the launcher rebuilds it with the current builder (0.06 -> 0.1173) |
| `configs/networks/nao_webots_body.network.json` | added on `main` by #128 (11 Dec, after this branch's code freeze); built by `scripts/build_nao_network_json.py` | 0.06 | Pyramidal, Sensory, Interneuron, Motor, Neuromodulatory; ratio omitted, i.e. 0.25 | yes | converted at load: 0.1173, as `nao_0`; not validated here; belongs with the `nao_0` follow-up |

Production today holds only the shared brain (and old backups) in the
orchestrator store; the fleet networks are held back
(`continuum_tenant_aarnn_fleet_networks_enable: false`).

### Check B: C. elegans (retuned + passed)

`examples/celegans_depth_probe`, scripted protocol, 4000 ms, seeds 7, 11, 13,
depths 5 and 3. Data: `nmda-mg-block-retune/check_b_celegans/`.

| network | depth | arm | hidden Hz | output Hz | silent / saturated hidden | synchronous frames | non-finite | V range (mV) |
|---|---|---|---|---|---|---|---|---|
| frozen | 5 | legacy | 4.99 | 14.54 | 0.007 / 0 | 0 | 0 | -185.0 to 29.98 |
| frozen | 5 | retuned | 5.01 (+0.5 %) | 13.21 (**-9.2 %**) | 0.007 / 0 | 0 | 0 | -185.0 to 29.99 |
| frozen | 3 | legacy | 4.99 | 14.54 | 0.007 / 0 | 0 | 0 | -185.0 to 29.98 |
| frozen | 3 | retuned | 5.01 (+0.5 %) | 13.21 (**-9.2 %**) | 0.007 / 0 | 0 | 0 | -185.0 to 29.99 |
| webots (`celegans_0`) | 5 | legacy | 5.00 | 15.29 | 0.007 / 0 | 0 | 0 | -185.0 to 30.00 |
| webots (`celegans_0`) | 5 | retuned | 5.04 (+0.8 %) | 13.35 (**-12.7 %**) | 0.010 / 0 | 0 | 0 | -185.0 to 29.98 |
| webots (`celegans_0`) | 3 | legacy | 5.00 | 15.29 | 0.007 / 0 | 0 | 0 | -185.0 to 30.00 |
| webots (`celegans_0`) | 3 | retuned | 5.04 (+0.8 %) | 13.35 (**-12.7 %**) | 0.010 / 0 | 0 | 0 | -185.0 to 29.98 |

- **Pass** on every criterion. The protocol is deterministic, so the three
  seeds give the same numbers.
- The retune moves the hidden layer back to legacy: +0.5 % and +0.8 %, against
  +10.8 % for the unconverted block in #123.
- **It leaves the output (muscle) stage 9.2 % (frozen) and 12.7 % (Webots)
  below legacy.** The unconverted block gave -0.7 % in #123. Both values are
  inside the +/-15 % criterion, but the Webots network sits near its edge.
  The muscles fire less because their ratio fell from 0.25 to 0.2203 while
  their inputs barely changed. The pre-registered rule is one ratio per type
  from the type's band, and muscle cells have the same band as interneurons.
  This shortfall is the first thing to check in the closed-loop gait, which
  was not run.
- Growth: the C. elegans files have growth off and the network is at its 302
  cap, so growth would add no cell here (the brief keeps growth on, capped at
  302). The pre-registered design ran them as stored.

### Check C: designed circuits with growth on (retuned + passed)

Output-silence probe, `--set growth_enabled=true` in both arms, all five
patterns, seeds 1-3, 1000 + 4000 steps. Data: `nmda-mg-block-retune/check_c_designed/`.

| network | hidden rate (all patterns, both arms) | output rate legacy = retuned | newborns per run | newborn type | max newborn NMDA state | criteria 1-4 |
|---|---|---|---|---|---|---|
| `nao_teach_1` | 0.013 Hz | 217.4 Hz | 4 | network default (`<untyped>`) | 0 | pass |
| `d1_mod` | 0 Hz | 69.8-84.0 Hz | 4 | `Growth:newborn` | 0.0002 | pass |
| `d1_nonmod` | 0 Hz | 71.1-76.1 Hz | 4 | `Growth:newborn` | 0.0002 | pass |
| `gnatc` | 0 Hz | 72.5 Hz (uniform) | 4 | `Growth:newborn` | 0.0004 | pass |

- Every rate is identical between the arms to the printed precision, for
  every pattern and seed; only currents and potential extremes differ in the
  fourth decimal (9 of 15 `nao_teach_1` pattern runs are bit-identical).
- The NMDA-carrying cells in these circuits are the four newborns per run,
  and in 5 s they receive almost no glutamate (NMDA state at most 0.0004),
  so the gate barely touches them. They are **retuned + passed**; over
  longer growth they become gate-sensitive, which this check cannot see.

### Check D: fleet networks (`nao_0` and `zebrafish_0` retuned + failed; flies not run)

Output-silence probe, `uniform` 20 Hz, seeds 1-3, warm-up 1000 + measured
250 steps for both networks (W = 1000: a `zebrafish_0` run took 12-21 min
with two probes sharing the laptop). Data: `nmda-mg-block-retune/check_d_fleet/`.

| network | series | legacy per seed | retuned per seed | legacy mean | retuned mean | change | inside legacy range | ok |
|---|---|---|---|---|---|---|---|---|
| `nao_0` | L0 | 199.0, 197.7, 198.2 | 157.0, 157.0, 157.0 | 198.3 | 157.0 | **-20.8 %** | no | **no** |
| `nao_0` | L1, L2, L3, output | 0 | 0 | 0 | 0 | equal | yes | yes |
| `zebrafish_0` | L0 | 178.9, 179.2, 179.0 | 153.0, 153.2, 152.8 | 179.1 | 153.0 | -14.6 % | no | yes |
| `zebrafish_0` | output | 2.75, 2.88, 3.38 | 5.25, 6.88, 6.38 | 3.00 | 6.17 | **+105.6 %** | no | **no** |

| network | criterion 1 (output not silenced) | criterion 2 (rates) | criterion 3 (health) | criterion 4 (growth) | verdict |
|---|---|---|---|---|---|
| `nao_0` | pass (output silent in both arms) | **fail**: L0 -20.8 % | pass: no non-finite, L0 saturated 0.33-0.35 -> 0.33, no layer mean at 200 Hz | pass: 5 L0 newborns per run in both arms, none deeper | **retuned + failed** |
| `zebrafish_0` | pass | **fail**: output +105.6 % (9-15 -> 25-26 active output cells) | pass: saturated 0.198 in both arms | pass: no newborns in either arm | **retuned + failed** |
| `drosophila_banc_0`, `drosophila_fafb_0` | - | - | - | - | **not run**: at 2 032 cells `zebrafish_0` already took 12-21 min per run; the fly networks (up to 20 466 cells) would not have finished six runs |

**Owner decision (11 Dec):** both failures are accepted as known failures, to
be retuned separately; the retune ships for the shared brain. Neither network
runs in production today (`continuum_tenant_aarnn_fleet_networks_enable:
false`), so the fleet stays held back until its own retune passes.

**Why these two fail.** Both are driven close to saturation by 20 Hz on
every channel, unlike the shared brain (L0 about 62 Hz) and C. elegans (5 Hz).
The probe's per-type operating point for L0 (seed 1; voltage quantiles
5/50/95 % of all cell-steps; g = time-mean legacy gate or Mg2+-block factor
at the sampled potentials):

| network | L0 type | rate legacy -> retuned (Hz) | V 5/50/95 % legacy (mV) | V 5/50/95 % retuned (mV) | g legacy | g block (retuned arm) |
|---|---|---|---|---|---|---|
| `nao_0` | Pyramidal | 170 -> 118 | -78 / -64 / +24 | -102 / -74 / +12 | 0.33 | 0.14 |
| `nao_0` | Sensory | 159 -> 115 | -78 / -64 / +24 | -102 / -74 / +4 | 0.34 | 0.22 |
| `nao_0` | Interneuron | 267 -> 231 | -64 / -64 / +6 | -68 / -64 / +26 | 0.34 | 0.14 |
| `zebrafish_0` | Sensory | 150 -> 114 | -76 / -64 / +22 | -102 / -78 / +22 | 0.40 | -0.05 |
| `zebrafish_0` | Motor | 153 -> 127 | -74 / -64 / 0 | -104 / -80 / +10 | 0.38 | 0.11 |
| `zebrafish_0` | Interneuron | 291 -> 287 | -64 / -64 / 0 | -64 / -64 / +2 | 0.44 | 0.38 |

- The retune weights the charge match over rest to threshold. These cells
  spend more than 5 % of their steps at or above 0 mV, where the legacy gate
  is near 1 but the block's driving force is zero or outward (E = 0 mV).
  Under the block the NMDA state integrates ungated and builds to 36-67
  (against 22-37 for the gated legacy state), so that outward current is
  large: the retuned arm's lower 5 % potential falls to -102 to -104 mV
  (legacy -74 to -78 mV), and the zebrafish sensory cells carry a net
  outward NMDA current over the window (g = -0.05).
- The `zebrafish_0` output stage receives from that layer and fires twice as
  often. Its own NMDA input is small (state 0.07), so the rise is a change in
  what L0 sends, not in the output cells' own gate. The probe does not
  separate this further.
- For the follow-up: fit the charge over the potentials these networks
  actually occupy (the full per-type voltage histograms are in the kept probe
  outputs, see below), and check which membrane potential the block sees on
  the steps around a spike. The stored potential after a spike is the reset
  value (`izh_transition`), yet 5 % of the sampled cell-steps sit at +4 to
  +26 mV.

**Amendment (exploratory, added after the code freeze, outside the verdict):
`nao_0` uniform-ratio sweep.** The same probe and seeds, every type of
`nao_0` set to one ratio under the block (`--nmda-ratios`), against the
legacy arm above (the rule gives 0.1173):

| ratio under the block | L0 Hz (seeds 1-3) | change vs legacy | L0 saturated fraction | criteria 1-4 |
|---|---|---|---|---|
| 0.1173 (the rule) | 157.0, 157.0, 157.0 | -20.8 % | 0.33 | fails 2 |
| 0.15 | 171.5, 174.1, 173.0 | -12.8 % | 0.33 | pass |
| 0.20 | 187.4, 186.7, 188.2 | -5.5 % | 0.35-0.36 | pass |
| 0.25 (stored ratio, unconverted) | 197.3, 200.5, 197.0 | -0.0 % | 0.43-0.46 | fails 3 (saturation +0.11, one seed's layer mean at 200 Hz) |

A single ratio between 0.15 and 0.20 would pass `nao_0`. That is the size of
correction the follow-up's operating-point fit should reproduce from the
biology, rather than a ratio chosen from this sweep. Data:
`check_d_fleet/nao_0_ratio_sweep_amendment/`.

### Check A: production shared brain (retuned + failed: criterion 1, seed 3)

Stage 1: pattern `uniform`, seeds 1-3 x 2 arms, warm-up 1200 + measured 300
steps, all six runs complete (10:43-13:17 UTC, 19-35 min each). Data:
`nmda-mg-block-retune/check_a_shared/uniform/`.

| series | legacy per seed | retuned per seed | legacy mean | retuned mean | change | inside legacy range | criterion 2 |
|---|---|---|---|---|---|---|---|
| L0 (3 155-3 157 cells) | 61.10, 61.55, 62.23 | 62.89, 62.98, 63.13 | 61.63 | 63.00 | +2.2 % | no | pass |
| L1 (6 499-6 501 cells) | 1.806, 2.489, 2.100 | 2.305, 2.241, 2.402 | 2.132 | 2.316 | +8.7 % | yes | pass |
| output (16 cells) | 0.000, 0.833, 0.208 | 0.000, 0.417, **0.000** | 0.347 | 0.139 | -60.0 % | yes | pass |

| criterion | result |
|---|---|
| 1. output never silent where legacy fires | **fail**: seed 3, legacy output 0.208 Hz (one cell, one spike in the window), retuned 0 Hz (highest output potential -58.7 mV). Seed 1: legacy silent, so no constraint; seed 2: both arms fire. |
| 2. rates within +/-15 % or inside the legacy range | pass (see the table) |
| 3. numerical health | pass: no non-finite potential; L0 saturated fraction 0.022-0.024 legacy, 0.0003-0.0006 retuned; no layer mean near 200 Hz |
| 4. growth balance | pass: retuned seed means L0 2.67 [2, 4], L1 4.33 [3, 5], left 5.00 [5, 6], right 2.00 [1, 2] |

**Check A fails** on criterion 1, which the pre-registration applies to every
seed. Stage 2 (`sparse_a`) was stopped after the failure: it cannot change
the verdict, and only one of its six runs had completed, so it does not
count. The 4 s exploratory pair was not run.

How narrow the failure is, and why it is not only chance:
- The output stage of the production brain is near silence in both arms:
  across the three seeds legacy fires 0, 4 and 1 of 16 output cells, the
  retune 0, 1 and 0 (the output-silence problem of draft PR #51).
  The failing seed turns on a single spike.
- The drive behind it is a systematic change, not a seed effect. The mean
  synaptic current into the output cells falls from 0.41-0.53 (legacy) to
  0.05-0.08 (retuned) in every seed, -85 to -90 %. Excitation and
  inhibition nearly cancel there, so a modest loss of excitation shows up
  large in the net current. The AMPA state into the output cells is about
  unchanged (0.21-0.26 legacy, 0.19-0.24 retuned). The NMDA current falls
  from 0.43-0.57 (legacy: the state is the current) to about 0.21 (retuned:
  state 0.70-0.75 times the time-mean block factor 0.29).
- Mechanism, for the retune's next iteration. The output cells sit at rest
  (-72 to -68 mV for 90 % of their steps) and fire only on input volleys.
  At -70 mV the legacy gate passes 0.23 and the block 0.29, so the rule's
  ratio (0.1643) gives the block 18 % less NMDA charge than legacy for a
  cell held at rest. On top of that, the legacy gate is sampled when each
  deposit arrives, and deposits arrive when the volley has already
  depolarised the cell. From the arms' NMDA/AMPA state ratios, the legacy
  gate per deposit averages about 0.31-0.42 here, against a time mean of
  0.23 (an estimate: the effective kernel ratio varies by seed). The band
  rule weights all potentials from rest to threshold equally and
  misses both. L0 and L1 are driven well above rest and match.

### Verdicts

| network | verdict | failed criteria / notes |
|---|---|---|
| Shared brain `neuralmimicry-shared-snn` (Check A) | **retuned + failed** | criterion 1, `uniform` seed 3: one output spike under legacy, none under the retune; output drive -85 to -90 % in every seed. L0 +2.2 %, L1 +8.7 %, health and growth pass. Stage 2 stopped (does not count). |
| C. elegans frozen and `celegans_0` (Check B) | **retuned + passed** | hidden +0.5 % / +0.8 %; output (muscles) -9.2 % / -12.7 %, inside +/-15 % |
| Designed circuits `nao_teach_1`, `d1_mod`, `d1_nonmod`, `gnatc` (Check C) | **retuned + passed** | identical rates; newborns carry almost no NMDA in 5 s |
| `nao_0` (Check D) | **retuned + failed** | criterion 2: L0 -20.8 %. Accepted by the owner as a known failure, to be retuned separately; not in production |
| `zebrafish_0` (Check D) | **retuned + failed** | criterion 2: output +105.6 %. Accepted by the owner as a known failure, to be retuned separately; not in production |
| `drosophila_banc_0`, `drosophila_fafb_0` | **not run** | too slow for the session (see Check D) |
| `nao_webots_body.network.json` (#128, after the freeze) | **not run** | converts at load as `nao_0`; belongs with the `nao_0` follow-up |
| Tenant startup template | not run separately | same default profile and conversion as the shared brain (0.1643) |

**Release decision under the pre-registered rule: not recommended.** Check A
fails, and `nao_0` and `zebrafish_0` fail. The owner's decision of 11 Dec
(ship with the D7 release once Check A passes; retune `nao_0` and
`zebrafish_0` separately) was conditional on Check A passing, so #105 and
this conversion stay undeployed. Production keeps 388aa55 and the legacy
gate. If the owner chooses to ship anyway, on the grounds that the failure
is one spike of a near-silent output stage, the requirements below apply.
The measured cost is a 60 % lower mean output rate in this check (0.35 to
0.14 Hz) and much weaker drive into the output stage.

**What the next retune iteration should do (one fit, all networks).**
- Match charge at the potentials each cell type actually occupies, taken
  from the probe's per-type voltage histograms (kept, see below), not a
  uniform band.
- Weight the legacy gate as it was applied, once per deposit at its arrival
  potential.
- Check the outcome per population, including output stages near rest and
  layers driven near saturation (Check D).

The three failures point the same way. The band rule under-weights the
potentials where the legacy gate mattered: the depolarised arrival
potential of volleys for cells at rest, and potentials at or above 0 mV for
saturated cells.

### What the #105 deploy needs

- **Ship in one release with #105 and the D7 backup fix (#130/#131)**, whenever
  it ships. #105 is already on `main`; without this conversion the production
  snapshot runs under the block with its legacy ratios (shared brain L0
  +32 %, the #123 failure). The branch merges cleanly with `main` and with
  #131's head (checked 11 Dec).
- **Production 388aa55 must not load anything this release has written.**
  388aa55 predates #105: it does not know `aarnn_nmda_gate_model` and
  ignores it. It would run the converted ratios (for example 0.1643 instead
  of 0.25) under the legacy gate, which leaves the network under-driven. This
  covers:
  - the new explicit configs (`config.json`, `nao_config.json`,
    `webots_world/configs/*.json`);
  - any snapshot or backup saved by the new release. The first save after
    the upgrade writes the gate field and the converted ratios.
- **Rollback:** keep a copy of the last 388aa55 snapshot from before the
  upgrade. A rollback restores that copy, not a snapshot saved by the new
  release.
- **No mixed releases on one network.** A new process converts a legacy
  payload on decode, but an old worker sent a converted payload by a new
  orchestrator would run it under the legacy gate. With one host restarted
  at a time, upgrade the workers before the orchestrator, or hold the
  network paused until every node runs the new release.
- **Check after the upgrade:**
  - The process log has `[info] NMDA gate migration: legacy NMDA gate
    (s=0.040/mV) -> Mg2+ block; NMDA ratio <default> 0.2500->0.1643, ...`
    once per process, and no `[warn]` line. A warning means a type's NMDA
    share would drop to 0, which happens only for a legacy sensitivity of
    about 0.12/mV or more; none of the deployed networks is that steep.
  - Shared-brain L0 and L1 rates stay within the Check A bands.
- **Fleet networks stay held back:** `continuum_tenant_aarnn_fleet_networks_enable: false`.
  `nao_0` and `zebrafish_0` failed and will be retuned separately (owner
  decision). The fly networks were not run. `celegans_0` passed Check B,
  with its muscle output 12.7 % below legacy.

### Kept for the follow-up

Laptop, `~/.cache/aarnn-nmda-retune/` (not in the repository; the
compile cache `~/.cache/aarnn-targets/nmda-retune` was deleted):
- `bin/val/`: `output_silence_probe`, `celegans_depth_probe`,
  `growth_balance_probe` and `nmda_retune_configs`, built from `b401f726`, with
  `SHA256SUMS`. `bin/fit/` holds the fit-phase build.
- `nets/`: `network_nao.json` (`nao_0`), `network_zebrafish.json`, the two
  C. elegans files and the designed circuits, as tested.
- `out/`: every run's full probe output, including the per-type voltage
  histograms that the repository copies drop. That covers `D_nao`,
  `D_nao_expl` and `D_zebrafish` (both arms), `A_uniform`, the fit runs, B
  and C. `A_sparse_a/legacy_s1.json` is the one stage-2 run that completed.
- `snap/shared.snapshot.json`: the read-only production snapshot copy used by
  Check A (2.6 GB, sha256 `b373f6aa50f74fe2...`), and `manifest.json`, kept
  because Check A failed and the next iteration refits the shared brain.
  Delete it if a fresh copy is preferred.
- `ratios/` (the sweep's ratio files), `scheduler/` (the slot scripts), and
  `logs/`.
- Reproduce a run with `docs/qa/nmda-mg-block-retune/scripts/run_silence.sh`.
  Summarise the operating points with `scheduler/oppt.py RUN.json...`.
