# NMDA Mg-block retune of every network (#105 follow-up)

> **Shipping status (12 Dec 2026).** This is the QA record of the retune,
> copied unchanged below this note. The record branch
> `qa/nmda-amend4-prereg` (at `80e95dfc`) holds its full history, in which
> the pre-registration and every amendment were committed before their
> runs. It also holds the scripts and data under
> `docs/qa/nmda-mg-block-retune/`, and the probes; paths to those below
> refer to that branch.
>
> What ships:
> - **Converted to the Mg2+ block** (`src/aarnn/nmda_retune.rs`,
>   `RETUNED_FAMILIES`): the families whose networks passed amendment 4.
>   - C. elegans (NematodeWorm 0.02): the frozen network and `celegans_0`.
>   - The designed circuits (`ClumpingDesign::None` 0.02, band rule).
>   - The NAO fleet (HumanBrain 0.06): `nao_0`, `nao_webots_body` and
>     `nao_plus_body`.
>   - `zebrafish_0` (ZebraFish 0.025).
> - **Kept on the legacy gate: the shared brain's family** (HumanBrain
>   0.04, `SHARED_BRAIN_FAMILY`).
>   - The owner decided on 12 Dec 2026 to regrow the shared brain from a
>     single neuron, alongside the existing one. The existing brain keeps
>     its current legacy gate and ratios.
>   - The regrown brain's NMDA ratios are a separate design.
>   - So the amendment 4 shared-brain entries (the HumanBrain 0.04 rows of
>     the table and the `config.json` ratios) do not ship, and
>     `config.json` names the legacy gate.
>   - This family also covers `NetworkConfig::default()` and the tenant
>     startup template, which stay legacy too.
> - **Unvalidated families keep the legacy gate** until each is validated:
>   the fruit fly (0.03), hexapod (0.028) and `nao_network.json` (0.2)
>   families.
>
> Statuses below ("pre-registration", "recommended") are as recorded at the
> time.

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

Round 1 (the band rule). The refit, its pre-registration and its results
are in [Amendment 2](#amendment-2-refit-from-measured-operating-points) at
the end.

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
| Shared brain `neuralmimicry-shared-snn` | production orchestrator store on cpu-b: snapshot by 388aa55 and the workspace manifest's engine spec | 0.04 | all 25 types (hidden and output), ratio 0.25 | yes (growth on; newborns take laminar types) | converted at load, both snapshot and manifest; ratio 0.1643 (LTS 0.1644) |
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

---

## Amendment 2: refit from measured operating points

Status: **pre-registration of the refit's validation**, written 11 Dec 2026
after the refit's fit phase and before any of its validation runs: committed
as `7f18b2a2` at 15:45:29 UTC, and the first validation run started at
15:45:45 UTC. (This line first gave an estimated 15:50; corrected before any
validation result existed.)
Everything above is unchanged and stays the record of round 1. This
amendment's results go under "Amendment 2 results" at the end.

### Why

Round 1 failed Check A (criterion 1: the shared brain's output stage lost its
one spike on seed 3, with its drive 85-90 % lower in every seed) and Check D
(`nao_0` L0 -20.8 %, `zebrafish_0` output +105.6 %). The owner asked for a
refit that every network passes, grounded in biology: [Mg2+] and the block's
slope stay physiological, kinetics, weights and GABA stay as they are, the
per-type NMDA/AMPA ratio is the parameter, and a per-type synaptic gain only
if the ratio alone cannot do it. The band rule averaged both gates uniformly
from rest to threshold. The refit uses each type's measured operating point
instead.

### The potential the block sees around spikes (a bug, fixed)

The synaptic filter evaluates the block once per step, at the potential the
previous step left, and the membrane holds that current for the whole 1 ms
step (two 0.5 ms Euler sub-steps). After a spike that potential is the reset
value. On the step after an upstroke sub-step it is the upstroke potential,
between the NMDA reversal potential (0 mV) and the +30 mV peak, where the
block's current is outward. The probe now records these steps per type:
whether they cross the peak in the next step, the potential they end at, and
the steps since the last spike of every sample below -90 mV.

- Under the legacy gate the NMDA current is never outward, and every such
  step crossed the peak in every legacy run (0.2-6.3 % of all cell-steps).
  Round 1's retuned runs crossed too.
- With larger NMDA ratios in the saturated networks, the outward current of
  their large ungated NMDA states (means of 90-106 in `nao_0` pyramidal and
  sensory cells and in `zebrafish_0`) **aborted spikes and drove the membrane
  through the reversal potential to the integrator's -185 mV floor within one
  step**. Seed-99 runs with the first refit candidate (below): 559 of 1 882
  upstroke steps in `nao_0` and 9 575 of 30 720 in `zebrafish_0` did not
  cross; 27 % of `zebrafish_0`'s cell-steps sat below -90 mV (legacy 0 %).
- A conductance cannot carry the membrane past its own reversal potential:
  its current vanishes there. The real upstroke spends a fraction of a
  millisecond above 0 mV; holding its outward current for the full step is a
  discretisation artefact.
- **Fix:** `MgBlock::step_gate`, the block's factor without its outward part
  (0 at and above the reversal potential), is what the synaptic filter, the
  depth-0 charge path and the OpenCL and CUDA `syn_filter` kernels now apply.
  `conductance_gate` keeps the full current-voltage curve. The legacy gate
  is unchanged. Tests: `neuron_kernels::spike_upstroke_crosses_with_the_step_gate`
  (the held outward current aborts upstrokes and carries the membrane to the
  floor; with the step gate every preset crosses and resets, fired or
  refractory-blocked) and `dynamics::mg_block_gates_the_current_not_the_deposit`.
- Effect on seed 99 (`nao_0`, same ratios): every upstroke crosses, the
  lowest potential is -106.5 mV instead of -185 mV, and L0 moves from -7.5 %
  to -8.9 % (within the run-to-run spread of the legacy arm).
- The remaining potentials below -90 mV (about 3 % of `nao_0` L0 cell-steps,
  16-63 ms after a spike) are the after-hyperpolarisation of cells bursting
  near 200 Hz: the recovery variable is large and the block closes at those
  potentials while the legacy gate's deposits did not. That is the model's
  dynamics, not an artefact, and is kept.

### The refit (method, fixed here)

- **What changes:** as in round 1, only each cell type's NMDA ratio and the
  network default's; no per-type synaptic gain (the ratio alone was enough
  on the fit seed, see the fit record). [Mg2+] 1 mM, slope 0.062/mV,
  reversal 0 mV, kinetics, gains, weights, thresholds and homeostatic state
  are unchanged. Plus the step-gate fix above, which applies to every
  network under the block.
- **Operating point, measured.** For each network family the platform ships,
  a legacy-gate run on fit seed 99 (`uniform` 20 Hz, the stage-1 length of
  its check) with the probe, which replays every cell's own NMDA input
  through both gates on the cell's legacy voltage trajectory. Per type:
  - `q_legacy`: the NMDA current under the legacy gate (each deposit scaled
    once at its arrival potential), `q_mg`: under the block's step gate at
    every step of the deposit's decay;
  - counted on the steps whose current reaches the membrane (all but the
    upstroke steps that cross the peak);
  - weighted by how closely the step preceded a spike of the same cell:
    `sum over later spikes of exp(-(t_spike - t) / tau_w)`, per spike.
- **Rule:** `r' = r q_legacy / q_mg`: the NMDA charge that leads up to the
  type's spikes is the same under both gates.
- **Why spike-triggered.** The first refit candidate kept the total
  glutamatergic charge of every step (occupancy-weighted, as the owner's
  brief describes it). It overshot C. elegans by 14-31 % on the fit seed:
  its cells rest at -68 to -70 mV, where the block passes 15-20 % less than
  the legacy gate, so the all-step charge asked for ratios of 0.27-0.30, but
  they fire on volleys whose depolarisation the block amplifies. What
  decides firing is the charge ahead of a spike. For a cell firing near
  saturation that is its whole interspike interval, including the
  after-hyperpolarisation where the block passes little; for a cell resting
  between volleys it is the approach to threshold. The weighting gives both
  without a regime switch.
- **Why the NMDA charge, not AMPA + NMDA.** The gate change acts on the NMDA
  conductance alone. Over a 10-20 ms window AMPA and NMDA charges are of the
  same size, so changing the ratio barely changes their sum and keeping the
  sum is ill-conditioned (it gave negative ratios for several C. elegans
  types). The AMPA share follows the ratio, `(1 - r') / (1 - r)`.
- **Families and fallback** (family = clumping design and legacy
  sensitivity):
  - (HumanBrain, 0.04): production shared brain (also the tenant startup
    template, which is HumanBrain at the default 0.04);
  - (HumanBrain, 0.06): the NAO fleet network, pooled over `nao_0`
    (`network_nao.json`), `nao_webots_body` (#128) and `nao_plus_body`
    (#129, not on `main`);
  - (ZebraFish, 0.025): `zebrafish_0`;
  - (NematodeWorm, 0.02): `celegans_0` and the frozen depth-study network,
    pooled.
  A type with fewer than 20 spikes in its family's fit runs takes the
  family's pooled entry (`*`); the network default biology takes its own
  entry, else `*`. Families not measured keep round 1's band rule: the
  designed circuits (None, 0.02, Check C), the fly connectomes
  (FruitFly, 0.03), Hexapod and the other repository configs.
- **Where it runs:** unchanged (load-time conversion of a configuration
  without the gate field). The table is `MEASURED_OPERATING_POINTS` in
  `src/aarnn/nmda_retune.rs`; `occupancy_fit.py` turns probe outputs into it.
  The repository configs of measured families (`config.json`,
  `nao_config.json`, `webots_world/configs/config_nao_webots.json`,
  `config_celegans_mujoco.json`, `config_celegans_webots.json`) are
  rewritten with the refit's explicit values. The biomimicry profiles, when
  they build a new network under the block, use the same table
  (`retune_profile_nmda_for_mg_block`): a new human, zebrafish or C. elegans
  network gets the ratios a legacy network of its family converts to (round
  1 gave them the band; the fly and hexapod profiles keep it).

### Validation design (fixed here)

Arms, criteria 1-4 and the verdict rule are round 1's, unchanged. Every arm
is run again, legacy included: the legacy arm is not bit-reproducible across
processes (the same `nao_0` seed gave 199.0 and 201.4 Hz), and the step-gate
fix changes the retuned arm. Same build for both arms (below), laptop only,
at most two probe processes at a time, each under a 6 GB scope (4 GB for the
C. elegans probe), `NM_DISABLE_OPENCL=1 NM_MORPHO_ASYNC=1`, growth on as
stored.

- **Check A (decides the deploy):** the same read-only production snapshot
  copy as round 1 (sha256 `b373f6aa50f74fe2...`). Stage 1 `uniform`, seeds
  1-3 x 2 arms, 1200 + 300 steps; stage 2 `sparse_a`, same design, if time
  remains (counts only if all six runs complete). The output stage is
  reported per seed: rate, active cells, mean drive and its AMPA/NMDA/GABA
  states.
- **Check B:** as round 1 (depth probe, scripted protocol, 4000 ms, seeds 7,
  11, 13, depths 5 and 3, frozen and `celegans_0`). Growth is off in both
  files and the network sits at its 302 + I/O cap, so growth adds no cell;
  run as stored, as in round 1.
- **Check C:** as round 1 (four designed circuits, five patterns, seeds 1-3,
  1000 + 4000 steps, `--set growth_enabled=true` in both arms). Their family
  is not measured, so their conversion is round 1's; the check covers the
  step-gate fix.
- **Check D:** `nao_0`, `zebrafish_0`, and now also `nao_webots_body` (#128)
  and `nao_plus_body` (#129, from its branch), `uniform` seeds 1-3 x 2 arms,
  1000 + 250 steps. The fly connectomes are not run (too slow, as in round
  1); they keep the band rule and are reported as not run.
- **Repository configs and tests:** the five rewritten configs reload
  unchanged; `cargo test --lib` for `nmda`, `dynamics`, `neuron_kernels`,
  `mg_block` and `config::tests` passes; the table regenerates from the
  committed fit outputs (`amend2/fit/`) exactly.

### Fit record (amendment 2)

Fit seed 99 only, `uniform` 20 Hz, each network at its check's length
(shared brain 1200 + 300 steps, the others 1000 + 250), one legacy run per
network (two for the NAO and C. elegans families, pooled as above), then each
candidate as fixed per-type ratio files (`--no-nmda-migration --set
aarnn_nmda_gate_model="mg_block" --nmda-ratios FILE`, written by
`occupancy_fit.py` and expanded to every type with the `*` fallback, exactly
as the conversion applies them). Percentages are against the legacy run of
the same build. Outputs: `nmda-mg-block-retune/amend2/fit/` (voltage
histograms reduced to quantiles): `F_*` legacy and `K_*` candidate-1 runs
(build 2, before the step gate); `F3_*` legacy runs with the spike-triggered
traces, from which the table is fitted, and `K3_*` candidates 2 and 3 plus
the `nao_0` step-gate check (`nao0_band`, `nao0_feltfix`) (build 3);
`R_repro` the repeated legacy run; `ratios/` the candidates' ratio files.
Network keys: `shared`, `nao0`, `naowb`/`naopb` (`nao_webots_body`,
`nao_plus_body`), `zf`, `cewb`/`cewe` (`celegans_0`), `cefz`/`cefr` (frozen).

| candidate | shared brain L0 / L1 | shared output drive (legacy -> candidate) | `nao_0` / `nao_webots_body` / `nao_plus_body` L0 | `zebrafish_0` L0 / output | `celegans_0` hidden / output | C. elegans frozen hidden / output | sum of squared rel. errors |
|---|---|---|---|---|---|---|---|
| 1: all-step occupancy, AMPA + NMDA charge (no step gate yet) | +9.4 % / +10.6 % | 0.233 -> **-0.599** | -7.5 / -8.4 / -7.3 % | -6.7 % / +45.7 % | **+30.6 %** / +28.2 % | **+20.0 %** / +14.4 % | 0.49 |
| 2: spike-triggered NMDA charge, tau_w 10 ms | -1.0 % / +15.8 % | 0.334 -> 0.346 | -8.2 / -8.6 / -9.4 % | -8.1 % / +22.2 % | -1.8 % / -9.9 % | -3.3 % / -10.6 % | **0.126** |
| 3: spike-triggered NMDA charge, tau_w 20 ms | +2.7 % / +10.0 % | 0.334 -> **0.026** | -5.8 / -8.5 / -6.7 % | -7.4 % / +41.7 % | +5.0 % / -1.7 % | +2.1 % / -10.4 % | 0.219 |
| round 1 band (for reference, with the step gate) | - | - | -21.3 % (`nao_0`) | - | - | - | - |

- Every shared-brain arm had a silent output stage on seed 99 (legacy too),
  so its output enters as the mean drive into the output cells, not as a
  rate. Candidate 1 turned that drive negative (output GABA state 0.29 ->
  0.77, and the output weights depressed by plasticity during the run,
  90.3 -> 79.9, where legacy potentiated them, 90.3 -> 95.3); round 1's
  uniform 0.172 and 0.188 did the same. Candidate 2 keeps it at legacy
  (output weights 90.3 -> 96.0, legacy 91.2). Candidate 3 kept the hidden
  layers closer but left the output stage almost no drive (0.334 -> 0.026,
  output GABA state 0.30 -> 0.36, output weights 90.3 -> 90.7). The
  output drive is a small difference of large excitatory and inhibitory
  terms and moves a lot with small changes upstream; seeds 1-3 test it.
- The sum runs over every hidden layer with a legacy rate above 0 and every
  output stage that fires under legacy (seven networks; shared brain output
  excluded, as above). Candidate 1 was run before the step-gate fix and
  against the build-2 legacy runs; the fix alone moves `nao_0` from -7.5 % to
  -8.9 % with the same ratios.
- **Chosen: candidate 2, tau_w = 10 ms** (smallest sum). The table is
  `MEASURED_OPERATING_POINTS` (30 entries).
- **Per-type gain: not used.** The ratio alone keeps every hidden layer
  within 10 % on the fit seed except the shared brain's L1 (2 Hz, +15.8 %
  here; its legacy seeds spread 1.81-2.49 Hz in round 1). The residual is
  `zebrafish_0`'s output stage, +22 %: its 32 cells get almost no NMDA of
  their own (state 0.01-0.05), and the zebrafish profile's output gain floor
  rescales the whole output current to a fixed peak every step, so a gain on
  the output type would be divided out; its rate moves against L0's
  (L0 -8 %, output +22 %; round 1 L0 -15 %, output +106 %). Raising the L0
  types' ratios or gains to close the last 8 % would be a fitted correction
  without a measurement behind it. Expected risk for validation:
  `zebrafish_0` criterion 2 (output), and the C. elegans muscles (ratio
  0.200 against round 1's 0.2203, which left `celegans_0`'s muscles 12.7 %
  below legacy in Check B).

Refit ratios (legacy 0.25 everywhere; the conversion computes
`0.25 q_legacy / q_mg` from the table):

| family | round 1 (band) | refit per type | pooled `*` (default biology and unlisted types) |
|---|---|---|---|
| shared brain (HumanBrain 0.04) | 0.1643 (LTS 0.1644) | L2/3 0.1459, L5 0.1495, L6 0.1434, PV 0.1759, SOM 0.1583, VIP 0.1418, Interneuron 0.1484, Pyramidal 0.1528 | 0.1571 (incl. the output stage) |
| NAO fleet (HumanBrain 0.06) | 0.1173 | Pyramidal 0.2765, Sensory 0.3011, Interneuron 0.1445, Motor 0.1413, Neuromodulatory 0.1593 | 0.1896 |
| `zebrafish_0` (ZebraFish 0.025) | 0.2056 | Sensory 0.2863, Motor 0.2584, Interneuron 0.1931 | 0.2412 |
| C. elegans (NematodeWorm 0.02) | 0.2203 | 0.190-0.244 per type (body-wall muscle 0.1999, motor ACh 0.2173, motor GABA 0.1904, sensory glutamate 0.2252, interneuron ACh 0.2246) | 0.2160 |
| designed circuits, flies, others | band, unchanged | - | - |

Every validation run uses code `8652f8b6` (table, step gate, profiles,
probes), built with the features above; this record is committed on top of
it. Binaries (sha256): `output_silence_probe` `26c4ef2fdee26f29...`,
`celegans_depth_probe` `e1358db113239ed0...`, `nmda_retune_configs`
`158ddb5a93194cc4...`. Run order: one slot runs Check A stage 1, then B, C
and D; the other runs B, C and D, then A; stage 2 last.

---

## Amendment 2 results

**Outcome (11 Dec 2026, 18:20 UTC): the refit fails, so the release is not
recommended.**
- It fails Check A, the shared brain, on criterion 1 (seed 2: the output
  stage fires under legacy and is silent under the refit) and on criterion 4
  (newborns shift towards the left hemisphere).
- It fails Check B for `celegans_0`: muscle output -16.4 %, against a limit
  of +/-15 %.
- It fails Check D for `zebrafish_0`: output stage +33.3 %.
- It passes the three NAO networks, which round 1 failed (L0 -8.3 to -8.8 %,
  against -20.8 % in round 1). It also passes the frozen C. elegans network
  and the designed circuits.
- The spike-time fix works: every upstroke step crossed the peak in every
  run, and no output-silence run reached the -185 mV floor.

Runs: 11 Dec 2026, 15:45:45-18:06:36 UTC, laptop, at most two probe
processes at a time. Code `8652f8b6`, binaries as pre-registered
(`output_silence_probe` `26c4ef2f...`, `celegans_depth_probe` `e1358db1...`).
Check A used the same snapshot copy as round 1 (sha256 `b373f6aa50f74fe2...`,
checked again before the runs). Data: `nmda-mg-block-retune/amend2/`.

### Check A: production shared brain (retuned + failed: criteria 1 and 4)

Stage 1: pattern `uniform`, seeds 1-3 x 2 arms, warm-up 1200 + measured 300
steps; all six runs completed (15:45-17:52 UTC, 18-26 min each).

| series | legacy per seed | retuned per seed | legacy mean | retuned mean | change | inside legacy range | criterion 2 |
|---|---|---|---|---|---|---|---|
| L0 (3 155-3 157 cells) | 61.22, 62.82, 61.80 | 60.91, 60.84, 61.30 | 61.95 | 61.02 | -1.5 % | no | pass |
| L1 (6 499-6 501 cells) | 2.160, 2.550, 2.304 | 1.913, 2.036, 2.712 | 2.338 | 2.220 | -5.0 % | yes | pass |
| output (16 cells) | 0.000, 3.125, 0.417 | 0.208, **0.000**, 3.125 | 1.181 | 1.111 | -5.9 % | yes | pass |

| criterion | result |
|---|---|
| 1. output never silent where legacy fires | **fail**: seed 2, legacy output 3.125 Hz (15 of 16 cells), retuned 0 Hz. Seed 1: legacy silent (no constraint), retuned one cell. Seed 3: legacy 0.42 Hz (2 cells), retuned 3.1 Hz (15 cells). |
| 2. rates within +/-15 % or inside the legacy range | pass (table above) |
| 3. numerical health | pass: no non-finite potential; L0 saturated fraction 0.020-0.023 legacy, 0-0.001 retuned; lowest potential -107 to -109 mV in both arms; every upstroke step crossed the peak |
| 4. growth balance | **fail**: per layer pass (L0 2.33 in [2, 3], L1 4.67 in [3, 5]), but left 6.33 outside [5, 6] and right 0.67 outside [1, 2]: of about 7 newborns per run, the refit puts 6-7 on the left, where legacy puts 5-6 |

Output stage per seed. "Mean drive" is the mean synaptic current into the
output cells; g is the time mean of the run's gate.

| seed | arm | output Hz | active cells | mean drive | output weights before -> after | AMPA state | NMDA state | GABA state | g |
|---|---|---|---|---|---|---|---|---|---|
| 1 | legacy | 0.000 | 0 | 0.351 | 90.3 -> 102.2 | 0.222 | 0.374 | 0.248 | 0.236 |
| 1 | retuned | 0.208 | 1 | 0.138 | 90.3 -> 99.5 | 0.228 | 0.766 | 0.317 | 0.292 |
| 2 | legacy | 3.125 | 15 | 1.155 | 90.3 -> 92.9 | 0.477 | 0.911 | 0.251 | 0.230 |
| 2 | retuned | 0.000 | 0 | 0.068 | 90.3 -> 96.6 | 0.203 | 0.713 | 0.347 | 0.292 |
| 3 | legacy | 0.417 | 2 | 0.786 | 90.3 -> 102.5 | 0.363 | 0.635 | 0.221 | 0.237 |
| 3 | retuned | 3.125 | 15 | 0.225 | 90.3 -> 90.5 | 0.390 | 0.728 | 0.383 | 0.292 |

- **The drive into the output stage is still 60-94 % lower in every seed**
  (round 1: 85-90 %). On the fit seed it matched (0.334 -> 0.346), but that
  did not carry over. The output rate is near all-or-none: legacy fires 0,
  15 and 2 cells; the refit fires 1, 0 and 15. So the seed-mean rate passes
  criterion 2 while seed 2 fails criterion 1.
- **Why: the refit never measured the output stage.** Its 16 cells (network
  default biology, `<untyped>`) fired no spike in the fit run, so under the
  20-spike rule they took the family's pooled point. That pool is the charge
  ahead of L0 and L1 spikes, and it gives 0.1571. A stage that rarely fires
  is driven by its subthreshold charge, not by charge ahead of spikes. Its
  own all-step NMDA charge gives ratios of 0.208 on the fit seed and 0.201,
  0.241 and 0.211 on the three legacy runs here. At 0.1571 its NMDA current
  is about a quarter below legacy (state 0.71-0.77 times g 0.29, against
  0.37-0.91 under legacy). Its GABA state is also higher (0.32-0.38 against
  0.22-0.25). The fallback rule, not the
  measurement, is what failed here.
- The left-right shift of newborns is small in absolute terms (about one
  newborn per run moves to the left). It is outside the legacy range of
  three seeds, so criterion 4 fails as pre-registered.

Stage 2 (`sparse_a`) was cut back to seed 1 after stage 1 failed (it cannot
change the verdict; a seed-2 legacy run already started was stopped). It
does not count. Seed 1 (legacy -> retuned): L0 61.4 -> 61.3 Hz (-0.1 %), L1
2.20 -> 2.24 Hz (+2.0 %), output silent -> one cell at 0.21 Hz, mean drive
into the output stage 0.160 -> 0.384, newborns left/right 7/0 -> 6/1,
every upstroke crossed. Under this pattern the drive rose rather than fell,
so the output stage's drive depends on the pattern and on plasticity during
the run, not only on its ratio.

### Check B: C. elegans (frozen retuned + passed; `celegans_0` retuned + failed)

Depth probe, scripted protocol, 4000 ms, seeds 7, 11, 13 (identical, as in
round 1), depths 5 and 3 (identical). Data: `amend2/check_b_celegans/`.

| network | arm | hidden Hz | output Hz | silent / saturated hidden | synchronous frames | non-finite | V range (mV) |
|---|---|---|---|---|---|---|---|
| frozen | legacy | 4.99 | 14.54 | 0.007 / 0 | 0 | 0 | -185.0 to 29.98 |
| frozen | retuned | 4.90 (-1.8 %) | 12.67 (-12.9 %) | 0.007 / 0 | 0 | 0 | -185.0 to 30.00 |
| webots (`celegans_0`) | legacy | 5.00 | 15.29 | 0.007 / 0 | 0 | 0 | -185.0 to 30.00 |
| webots (`celegans_0`) | retuned | 4.91 (-1.8 %) | 12.78 (**-16.4 %**) | 0.010 / 0 | 0 | 0 | -185.0 to 30.00 |

- The depth probe's potential range reaches the -185 mV floor in both arms,
  legacy included, as in round 1.
- **Frozen passes; `celegans_0` fails** the output criterion (+/-15 %) at
  -16.4 %, at both depths and every seed. This is the risk the fit record
  named: the body-wall muscles' refit ratio is 0.1999 (round 1 0.2203, which
  gave -12.7 %). The mean positive current into the muscles falls 24-27 %
  (legacy 3.24-3.40, retuned 2.47).
- Per muscle row (`celegans_0`): ventral -17.6 to -19.3 %, dorsal -12.3 to
  -14.6 %. Upstream, the cholinergic motor neurons fire 1-3 % less and the
  GABAergic ones (VD, DD; ratio 0.1904) 10-12 % less, so the loss is mostly
  the muscles' own NMDA share.
- **Exploratory, outside the verdict** (run after the failure was seen,
  `celegans_0`, depth 5, seed 7, every other type at its refit ratio):

  | `Muscle:body_wall` ratio | output Hz | vs legacy |
  |---|---|---|
  | 0.1999 (refit, explicit file) | 12.78 | -16.4 % |
  | 0.2203 (round 1) | 13.34 | -12.8 % |
  | 0.25 (unconverted) | 14.09 | -7.8 % |

  Even with the muscles unconverted the output stays 7.8 % low, so the
  motor and interneuron ratios carry part of the loss too. Data:
  `amend2/exploratory_celegans_muscle/`.
- Why the fit undershoots here: C. elegans cells fire at 4-17 Hz, so the
  charge that leads up to a spike is spread over an interspike interval of
  60-250 ms, ten times the 10 ms window. On the fit runs the muscles' ratio
  rises with the window: 0.154 (2 ms), 0.179 (5), 0.200 (10), 0.219 (20),
  0.237 (50 ms); the motor neurons' likewise (cholinergic 0.185 -> 0.250). The
  fit seed already showed the undershoot (`celegans_0` output -9.9 %); the
  scripted protocol, with its volleys, deepens it. A longer window does not
  suit the shared brain, whose output drive collapsed at 20 ms (fit record,
  candidate 3). A window scaled to each type's interspike interval would
  give both, but it is a new rule and has not been fitted or validated.

### Check C: designed circuits with growth on (retuned + passed)

Output-silence probe, `--set growth_enabled=true` in both arms, five
patterns, seeds 1-3, 1000 + 4000 steps. Data: `amend2/check_c_designed/`.
All four circuits pass every criterion; every rate is identical between the
arms to the printed precision for every pattern and seed, as in round 1.

| network | hidden rate (all patterns, both arms) | output rate legacy = retuned | newborns per run | newborn type | max newborn NMDA state | identical pattern runs |
|---|---|---|---|---|---|---|
| `nao_teach_1` | 0.013 Hz | 217.4 Hz | 4 | network default (`<untyped>`) | 0 | 9 of 15 |
| `d1_mod` | 0 Hz | 69.8-84.0 Hz | 4 | `Growth:newborn` | 0.0002 | 0 of 15 (currents differ in the fourth decimal) |
| `d1_nonmod` | 0 Hz | 71.1-76.1 Hz | 4 | `Growth:newborn` | 0.0002 | 0 of 15 |
| `gnatc` | 0 Hz | 69.4-83.6 Hz | 4 | `Growth:newborn` | 0.0004 | 0 of 15 |

### Check D: fleet networks (`nao_0`, `nao_webots_body`, `nao_plus_body` retuned + passed; `zebrafish_0` retuned + failed)

Output-silence probe, `uniform` 20 Hz, seeds 1-3, 1000 + 250 steps. Data:
`amend2/check_d_fleet/`.

| network | series | legacy per seed | retuned per seed | legacy mean | retuned mean | change | criteria 1-4 |
|---|---|---|---|---|---|---|---|
| `nao_0` | L0 | 198.7, 198.7, 198.5 | 180.5, 180.1, 182.7 | 198.6 | 181.1 | -8.8 % | pass |
| `nao_webots_body` (#128) | L0 | 197.2, 197.5, 197.1 | 180.2, 180.7, 181.6 | 197.3 | 180.8 | -8.3 % | pass |
| `nao_plus_body` (#129) | L0 | 197.1, 197.6, 197.0 | 179.8, 181.0, 179.4 | 197.2 | 180.1 | -8.7 % | pass |
| all three | L1-L3, output | 0 | 0 | 0 | 0 | equal | pass |
| `zebrafish_0` | L0 | 178.8, 179.6, 179.2 | 164.6, 164.8, 164.6 | 179.2 | 164.7 | -8.1 % | pass |
| `zebrafish_0` | output | 4.13, 4.25, 4.00 | 4.75, 5.63, 6.13 | 4.13 | 5.50 | **+33.3 %** | **fails 2** |

- NAO networks: no non-finite potential; L0 saturated fraction 0.33-0.35
  legacy, 0.333 retuned; 5 L0 newborns (all left) per run in both arms.
  Round 1 gave `nao_0` -20.8 %.
- **`zebrafish_0` fails criterion 2 on its output stage**, +33.3 % (15-16
  -> 21-23 active output cells; legacy range 4.00-4.25 Hz). L0 (-8.1 %)
  passes; saturated fraction 0.198 in both arms; no newborns in either arm;
  no non-finite potential. Round 1: L0 -14.6 %, output +105.6 %. As in round
  1 and on the fit seed (+22 %), the output moves against L0: the zebrafish
  profile's output gain floor rescales the output current to a fixed peak
  every step, and the mean drive into the output cells rises 3.5-4.5 times
  (0.24-0.43 -> 1.08-1.68). Closing it needs L0 itself matched, not a change
  at the output cells.
- **Spike upstrokes.** In every output-silence run of both arms (Checks A and
  D), every step that started on an upstroke crossed the peak (`nao_0` retuned:
  2 199-2 236 such steps per run, of which 1 109-1 141 were refractory-blocked
  and reset without a spike, as under legacy). In the NAO networks the
  lowest potential is -106.4 to -106.6 mV retuned (legacy -89.5 to -90.2 mV);
  2.6-2.9 % of the sampled cell-steps lie below -90 mV, the after-hyperpolarisation described in
  the pre-registration. Before the step-gate fix, the first candidate drove
  `nao_0` cells to -185 mV.
- **`zebrafish_0` spends far more time hyperpolarised.** No cell reaches the
  floor (lowest -106.2 mV) and every upstroke crosses, but 27 % of its
  sampled cell-steps lie between -106 and -90 mV under the block (legacy
  none; NAO 2.6-2.9 %). These are the after-hyperpolarisations of cells
  firing near 165 Hz with a large recovery variable: there the block passes
  almost no NMDA current, where the legacy gate's deposits, scaled at their
  arrival potential, kept depolarising the cell. It is the model's dynamics,
  not an artefact, and no criterion covers it, but it is a large change in
  the operating point and belongs with the zebrafish follow-up. (The
  pre-registration listed the 27 % seen with candidate 1 under the upstroke
  bug. That was wrong: the fix removed the -185 mV floor, not this, and the
  fit-seed run of the chosen candidate, made after the fix, already showed
  27 %; the fit record missed it.)

### Verdicts (amendment 2)

| network | verdict | failed criteria / notes |
|---|---|---|
| Shared brain `neuralmimicry-shared-snn` (Check A) | **retuned + failed** | criterion 1 (`uniform` seed 2: output 3.1 Hz -> silent) and criterion 4 (newborns left 6.33 vs [5, 6], right 0.67 vs [1, 2]). L0 -1.5 %, L1 -5.0 %, output seed mean -5.9 %, health passes; output drive -60 to -94 %. |
| C. elegans frozen (Check B) | **retuned + passed** | hidden -1.8 %, output -12.9 % |
| `celegans_0` (Check B) | **retuned + failed** | output (muscles) -16.4 % (limit +/-15 %); hidden -1.8 % |
| Designed circuits `nao_teach_1`, `d1_mod`, `d1_nonmod`, `gnatc` (Check C) | **retuned + passed** | identical rates; family not measured, so its conversion is round 1's |
| `nao_0` (Check D) | **retuned + passed** | L0 -8.8 % (round 1 -20.8 %) |
| `nao_webots_body` (#128, Check D) | **retuned + passed** | L0 -8.3 % |
| `nao_plus_body` (#129, Check D) | **retuned + passed** | L0 -8.7 % |
| `zebrafish_0` (Check D) | **retuned + failed** | criterion 2: output +33.3 % (L0 -8.1 % passes); 27 % of cell-steps below -90 mV |
| `drosophila_banc_0`, `drosophila_fafb_0` | **not run** | too slow; band rule, unchanged from round 1 |
| Tenant startup template | not run separately | HumanBrain at 0.04: converts with the shared brain's table |

**Release decision under the pre-registered rule: not recommended.** Check A
fails, and `celegans_0` and `zebrafish_0` fail. Nothing was deployed;
production keeps 388aa55 and the legacy gate. "What the #105 deploy needs"
in round 1 still applies whenever a retune passes.

**What amendment 2 shows, for the next iteration** (each item would need its
own pre-registered amendment and a full rerun):
- **Measured operating points fix the saturated NAO networks.** Their L0
  went from -20.8 % to -8.3 to -8.8 %. The step-gate fix is a bug fix in
  its own right and should stay whatever the ratios become.
- **A stage that rarely fires needs its own subthreshold charge, not the
  family's spike pool.** This covers the shared brain's output stage: from
  0.157 to about 0.20-0.24, measured on legacy runs.
- **The 10 ms window is too short for slowly firing cells.** C. elegans
  fires at 4-17 Hz. A window tied to each type's interspike interval would
  serve both C. elegans and the fast networks, but it is untested.
- **Saturated layers stay about 8 % low** (NAO, zebrafish L0). Through its
  output gain floor, the zebrafish output moves opposite to L0, so it needs
  L0 matched more closely. The zebrafish network also spends 27 % of its
  time below -90 mV under the block.

### Kept for the next iteration (amendment 2)

Laptop, `~/.cache/aarnn-nmda-retune/`. None of this is in the repository.
- `bin5/`: the validation binaries built from `8652f8b6`, with `SHA256SUMS`.
  Also kept: `bin2/`, `bin3a/` and `bin3b/`, the fit-phase builds that
  produced the fit record's runs (from the working tree before `8652f8b6`),
  and the round-1 binaries in `bin/`.
- `snap/shared.snapshot.json`: the production snapshot copy (2.6 GB, sha256
  `b373f6aa50f74fe2...`), kept because Check A failed again.
- `nets/` and `nets2/`: the fleet, C. elegans and designed networks as
  tested. `nets2/` holds `nao_webots_body` and `nao_plus_body`.
- `nets_x/`: the exploratory muscle-ratio files.
- `out2/`: the fit runs. `out3/`: the validation runs, the stage-2 seed-1
  pair and the muscle sweep. Both have the full per-type voltage histograms
  and the spike-triggered traces at 2, 5, 10, 20 and 50 ms, so another
  window or fallback rule can be fitted without new runs.
- `ratios2/`, `ratios3/` and `ratios_x/`: per-type ratios for every window,
  from `occupancy_fit.py`.
- `scheduler2/` (slot scripts, job lists, `cmp.py`, `outstage.py`,
  `upcheck.py`) and `logs3/`.

Deleted:
- the compile cache `~/.cache/aarnn-targets/nmda-retune2`;
- `bin4/`, a pre-final build that produced no recorded run;
- the partial outputs of the stopped stage-2 seed-2 run.

---

## Amendment 3: windows tied to the interspike interval, own charge for rarely firing stages, closed loop

Status: **pre-registration**, written 11 Dec 2026 before any amendment-3
ratio was computed and before any of its fit or validation runs. The commit
that adds this section is pushed to the side branch `qa/nmda-amend3-prereg`
for an external timestamp. The owner approved amendment 3 on 11 Dec, about
18:15 UTC. Everything above is unchanged and stays the record of rounds 1
and 2. This amendment's fit record and results are added below it later.

What was looked at before writing this:
- the amendment-2 results above;
- the per-type ratios of the 2, 5, 10, 20 and 50 ms windows on the fit-seed
  legacy runs (`out2/F3_*`, listed in the amendment-2 results);
- on the same fit-seed runs, each type's firing rate per population;
- on the amendment-2 candidate runs of the fit seed (`K3_*`, candidate 2),
  the NMDA charge the block passed on its own trajectory.

No validation seed was run.

### Why

Amendment 2 failed three networks, each for a reason its results traced:
- **Shared brain, output stage.** It fired no spike on the fit seed, so it
  took the family's pooled spike-triggered point (0.157). Its own all-step
  NMDA charge asks for 0.20-0.24.
- **`celegans_0` muscles.** They fire at 4-17 Hz, so the charge that leads
  up to their spikes spreads over 60-250 ms. The 10 ms window saw a tenth of
  it, and the ratios came out low (muscles 0.200; at 50 ms, 0.237).
- **`zebrafish_0` output.** It moves opposite to its input layer through
  the output gain floor, and L0 stayed about 8 % low, as did the NAO L0s.

**The NMDA charge the block actually passes, measured on the fit seed.**
On the candidate-2 runs, the charge the block passed on the network's own
block trajectory is lower than the replay on the legacy trajectory
predicted, per spike and per unit ratio:

| network | types | own-trajectory charge / replayed charge (10 ms window) |
|---|---|---|
| NAO | pyramidal, sensory | 0.81, 0.74 |
| `zebrafish_0` | motor, sensory | 0.85, 0.85 |
| shared brain | its types | 0.83-0.95 |
| C. elegans | muscles | 0.85 |

The types with the largest shortfalls also lost the most rate: NAO pyramidal
-14 % and sensory -20 % (L0 -8 %). The replay holds the voltage trajectory
fixed. Under the block, a saturated cell's after-hyperpolarisation deepens
and its recurrent input falls, so the block passes less than the replay
says. This is what keeps the saturated layers about 8 % low.

### The refit (method, fixed here)

Unchanged from amendment 2:
- **What changes.** Only each cell type's NMDA ratio and the network
  default's, plus the step gate, which stays.
- **What stays.** [Mg2+], slope, reversal, kinetics, gains, weights, GABA,
  thresholds and homeostatic state; no per-type gain; growth on as stored.
- **The matched quantity.** The NMDA charge, not AMPA + NMDA, counted on
  the steps whose current reaches the membrane, per unit ratio.
- **Families and fit runs.**
  - The four measured families and their pooling.
  - The fit-seed legacy runs (`out2/F3_*`: seed 99, `uniform` 20 Hz, each
    network at its check's length). No new legacy run is made.
  - Unmeasured families keep the band rule: the designed circuits, the
    flies, Hexapod and the other configs.
- **Where it runs.** The same load-time conversion. The profiles use the
  same table.

New:

1. **Window tied to each type's interspike interval.**
   - **Each group's interval.** For each (population, type) group of a type
     in the family's fit runs: spikes `s_p`, rate `f_p` (spikes per
     cell-step, in Hz), mean interval `ISI_p = 1000 / f_p` ms.
   - **The type's window.** `tau_T` is the spike-weighted geometric mean of
     the groups' `ISI_p`, `exp(sum s_p ln ISI_p / sum s_p)`, clamped to
     [2, 50] ms. These are the shortest and longest windows the fit runs
     recorded.
   - **Charges at the window.** `q_legacy` and `q_mg` at `tau_T` are
     interpolated linearly in `ln tau` between the two recorded windows
     that bracket it (exact at a recorded window).
   - **Open-loop ratio.** `r_0 = r q_legacy / q_mg`.
   - **Why geometric.** A type's spikes can come from populations firing at
     very different rates (shared brain L2/3: L0 at 35 Hz, L1 at 0.8 Hz).
     An arithmetic mean of intervals would follow the slow minority. The
     geometric mean matches the interpolation in `ln tau`.
   - **Limitations.**
     - A group's rate counts its silent cells too: the probe has no
       per-cell counts.
     - Types whose interval exceeds 50 ms, all of C. elegans, use the
       50 ms window.
2. **Rarely firing types use their own subthreshold charge.**
   - **Who.** A type with fewer than 20 spikes in its family's fit runs
     (unchanged threshold), and the network default biology (`<default>`)
     on the same terms.
   - **Rule.** It is fitted on its own all-step NMDA charge:
     `r_0 = r L_felt / M_felt`, the sums over all its cell-steps whose
     current reaches the membrane, under the legacy gate and under the
     block.
   - **Threshold.** This needs at least 10 units of pooled NMDA input
     (unchanged); otherwise the type takes the family entry.
   - **The family entry `*`.** It is for types with no cells in the fit
     runs. It pools every cell of the family, spike-triggered, with the
     window computed as in 1 over all of the family's groups.
3. **Closed loop: the charge is matched on each gate's own trajectory.**
   This is how the saturated layers are matched; the same rule applies to
   every entry.
   - **The block runs.** Run the family's fit networks under the block
     with the ratios `r_k` (every entry as above, applied as the conversion
     applies them, unlisted types at `*`). The runs use seed 99, `uniform`
     20 Hz and the fit lengths, with the amendment-2 binary
     (`output_silence_probe` `26c4ef2f...`, `--no-nmda-migration --set
     aarnn_nmda_gate_model="mg_block" --nmda-ratios FILE`).
   - **The matched charges.** For each entry, `Q_L = r q_legacy` on the
     legacy run, and `Q_M,k = r_k q_mg,k`, the block's charge on its own
     trajectory in that run. Both use the entry's basis (spike-triggered
     at `tau_T`, or all-step) and the family's pooling.
   - **Update.** A half step in log ratio:
     `r_(k+1) = r_k (Q_L / Q_M,k)^(1/2)`, bounded to [0, 1].
     - A spike-triggered entry with fewer than 20 spikes in the block run
       uses the all-step charges of both runs for that step.
     - An entry with no input in the block run keeps `r_k`.
   - **How many steps.** Exactly two block runs per network (k = 0, 1),
     and the final ratio is `r_2`. No further step is taken, whatever the
     runs show. Both runs are reported in the fit record and are not part
     of the verdict.
   - **Why a half step.** Raising a ratio moves the trajectory back toward
     legacy, which shrinks the shortfall. So a full step overshoots, and a
     half step is the plain damped fixed-point update.
   - **Why not the alternatives.**
     - Matching AMPA + NMDA stays out: it is ill-conditioned over short
       windows. For NAO pyramidal cells it would change the ratio only from
       0.265 to 0.270 at their window.
     - No per-type gain.
   - **The table.** Each entry of `MEASURED_OPERATING_POINTS` stores its
     window, basis, `q_legacy` and `q_mg` (open loop) and the closed-loop
     factor `c = r_2 / r_0`.
     - The conversion gives `r' = r_bio (q_legacy / q_mg) c`, bounded to
       [0, 1].
     - The repository configs of measured families are rewritten with
       these values, as in amendment 2.
     - The fit script (`scripts/isi_fit.py`) regenerates the table from the
       committed fit outputs.

### Validation design (fixed here)

Arms, criteria 1-4, Check B's criteria and the verdict rule are round 1's,
unchanged. The checks are amendment 2's, with the same networks, patterns,
seeds and lengths:
- **A:** the same snapshot copy (sha256 `b373f6aa50f74fe2...`, checked
  again). Stage 1 is `uniform`, seeds 1-3. Stage 2 is `sparse_a`, if time
  remains; it counts only if all six runs complete.
- **B:** seeds 7, 11 and 13, depths 5 and 3, frozen and `celegans_0`.
- **C:** four designed circuits, five patterns, seeds 1-3, with
  `--set growth_enabled=true`.
- **D:** `nao_0`, `nao_webots_body`, `nao_plus_body` and `zebrafish_0`,
  seeds 1-3. The flies are not run.

**How the runs are made.**
- Every arm is run again, legacy included, with one new build for both arms.
- `NM_DISABLE_OPENCL=1 NM_MORPHO_ASYNC=1`, growth on as stored, laptop only.
- At most two probe processes at a time, each under a 6 GB memory scope
  (4 GB for the C. elegans probe). From 02:30 to 08:30 UTC, at most one.
- The repository configs reload unchanged.
- `cargo test --lib` passes for `nmda`, `dynamics`, `neuron_kernels`,
  `mg_block` and `config::tests`.

**Not independent of the design.**
- Rule 2 was motivated by the output stage's all-step charge on the legacy
  runs of seeds 1-3.
- Rule 1 was motivated by Check B's deterministic protocol.
- So a pass on these seeds is weaker evidence than a pass on unseen seeds.
  The same seeds are kept so that the results compare with rounds 1 and 2
  and no failing seed is dropped.

**Expected risks.**
- **Shared brain.**
  - Longer windows raise most of its types' ratios (about 0.15 to
    0.17-0.19), and its output stage rises to about 0.2.
  - Amendment 2's 20 ms candidate cut the output drive on the fit seed.
  - The output stage is near all-or-none, so criteria 1 and 4 stay at risk.
- **`zebrafish_0` output.** It depends on the pattern of L0's activity
  through the output gain floor. Matching L0 may not match it.
- **Closed loop.** Two half steps may not reach the fixed point.

### Fit record (amendment 3)

Written after the fit and before any validation result. The method is
exactly as pre-registered and has no deviation.

**Timeline (11 Dec 2026, UTC).**

| time | event |
|---|---|
| 18:31:42 | pre-registration committed as `7b4859eb` (pushed 18:31:46) |
| 18:32 | open-loop ratios `r_0` computed from the legacy fit runs (`amend2/fit/F3_*`) |
| 18:33-18:48 | block runs at `r_0` (`B0_*`) |
| 18:49-19:06 | block runs at `r_1` (`B1_*`) |
| 19:06 | `r_2` computed, table written, binaries built |
| 19:20:42 | first validation run started |

**Fit runs.**
- All fit runs use seed 99, `uniform` 20 Hz, the fit lengths, and the
  amendment-2 probe binary `26c4ef2f...` with explicit ratio files.
- Outputs are in `nmda-mg-block-retune/amend3/fit/`:
  - `B0_*`, `B1_*`: the block runs, with voltage histograms reduced to
    quantiles;
  - `ratios/*_r0.json`, `*_r1.json`: the ratio files the runs used;
  - `ratios/*_r2_table.json`: the fit with every closed-loop step.
- The table regenerates exactly from the committed outputs (`isi_fit.py
  --legacy amend2/fit/F3_... --block0 amend3/fit/B0_... --block1
  amend3/fit/B1_...`).

Fit seed against the legacy run of the same network (`F3_*`). Candidate 2
is amendment 2's table, for reference.

| network | series | candidate 2 | block run at `r_0` | block run at `r_1` |
|---|---|---|---|---|
| shared brain | L0 / L1 | -1.0 % / +15.8 % | +4.7 % / +13.5 % | +6.6 % / +11.5 % |
| shared brain | output drive (legacy 0.334); output silent in every run, legacy too | 0.346 | **-0.087** | **-0.626** |
| `nao_0` / `nao_webots_body` / `nao_plus_body` | L0 | -8.2 / -8.6 / -9.4 % | -9.0 / -9.2 / -9.2 % | -5.5 / -6.0 / -6.0 % |
| `zebrafish_0` | L0 / output | -8.1 % / +22.2 % | -8.3 % / +30.6 % | -6.2 % / +33.3 % |
| `celegans_0` | hidden / output | -1.8 % / -9.9 % | +14.7 % / +8.8 % | +15.9 % / +13.6 % |
| C. elegans frozen | hidden / output | -3.3 % / -10.6 % | +10.0 % / -5.4 % | +12.1 % / +3.7 % |

**Ratios.** Every family uses legacy 0.25. The window is each type's
spike-weighted geometric-mean interspike interval, bounded to 2-50 ms;
"all-step" marks types fitted on their whole subthreshold charge.
`Q_mg / Q_legacy` is the charge the block passed on its own trajectory in
the `r_0` and `r_1` runs, against the legacy charge.

| family | entry | window | `r_0` | `r_1` | `r_2` (final) | `Q_mg / Q_legacy` at `r_0`, `r_1` |
|---|---|---|---|---|---|---|
| shared brain (HumanBrain 0.04) | `*` | 16.9 ms | 0.1700 | 0.1825 | 0.1887 | 0.868, 0.935 |
| | `<default>` (the output stage) | all-step | 0.2083 | 0.3002 | **0.5905** | **0.481, 0.258** |
| | Interneuron | 50 ms | 0.1840 | 0.2013 | 0.2123 | 0.835, 0.899 |
| | L2/3 pyramidal | 32.2 ms | 0.1825 | 0.1960 | 0.2027 | 0.867, 0.935 |
| | L5 pyramidal | 16.7 ms | 0.1646 | 0.1711 | 0.1739 | 0.925, 0.968 |
| | L6 corticothalamic | 35.4 ms | 0.1820 | 0.1947 | 0.2010 | 0.873, 0.938 |
| | PV | 7.0 ms | 0.1729 | 0.1859 | 0.1924 | 0.866, 0.934 |
| | Pyramidal | 50 ms | 0.1925 | 0.2427 | 0.2364 | 0.629, 1.054 |
| | SOM | 15.6 ms | 0.1690 | 0.1782 | 0.1833 | 0.899, 0.945 |
| | VIP | 27.4 ms | 0.1736 | 0.1818 | 0.1890 | 0.912, 0.925 |
| NAO fleet (HumanBrain 0.06) | `*` | 4.9 ms | 0.1845 | 0.1907 | 0.1928 | 0.936, 0.978 |
| | Pyramidal | 5.9 ms | 0.2691 | 0.2949 | 0.3009 | 0.833, 0.961 |
| | Sensory | 6.2 ms | 0.2940 | 0.3280 | 0.3333 | 0.803, 0.969 |
| | Interneuron | 3.8 ms | 0.1411 | 0.1484 | 0.1513 | 0.904, 0.962 |
| | Motor | 3.9 ms | 0.1392 | 0.1380 | 0.1375 | 1.017, 1.008 |
| | Neuromodulatory | 5.5 ms | 0.1550 | 0.1553 | 0.1555 | 0.996, 0.998 |
| `zebrafish_0` (ZebraFish 0.025) | `*` | 5.4 ms | 0.2361 | 0.2476 | 0.2512 | 0.909, 0.971 |
| | Sensory | 6.7 ms | 0.2811 | 0.3045 | 0.3145 | 0.852, 0.938 |
| | Motor (L0 and the output stage) | 6.6 ms | 0.2543 | 0.2743 | 0.2780 | 0.859, 0.973 |
| | Interneuron | 3.4 ms | 0.1896 | 0.1938 | 0.1958 | 0.956, 0.980 |
| C. elegans (NematodeWorm 0.02) | `*` | 50 ms | 0.2419 | 0.2452 | 0.2466 | 0.974, 0.989 |
| | body-wall muscle | 50 ms | 0.2375 | 0.2626 | 0.2747 | 0.818, 0.914 |
| | motor ACh / GABA | 50 ms | 0.2501 / 0.2082 | 0.2585 / 0.2293 | 0.2610 / 0.2372 | 0.936, 0.981 / 0.824, 0.934 |
| | interneuron ACh / glutamate | 50 ms | 0.2523 / 0.2532 | 0.2449 / 0.2561 | 0.2413 / 0.2505 | 1.061, 1.030 / 0.978, 1.045 |
| | sensory glutamate | 50 ms | 0.2558 | 0.2507 | 0.2500 | 1.041, 1.006 |
| | pharyngeal ACh / glutamate | 50 ms | 0.2390 / 0.2338 | 0.2178 / 0.2159 | 0.2069 / 0.2084 | 1.203, 1.108 / 1.173, 1.073 |
| | others (5 entries) | 50 ms or all-step | 0.257-0.297 | | 0.265-0.318 | |

**What the fit shows.**
- **The closed loop converges for every entry but one.** After the `r_1`
  run, every entry's charge is within 11 % of legacy, most within 5 %, all
  but the shared brain's output stage.
- **The shared brain's output stage diverges.** Its charge fell as its
  ratio rose (0.48 of legacy at 0.208, then 0.26 at 0.300). The drive into
  it went negative (0.334 under legacy, then -0.087, then -0.626), because
  the hidden layers fire more and inhibit it more. The pre-registered rule
  then gives 0.5905, and no further step is taken.
  - That ratio compensates for less input, not for the gate.
  - Check A decides whether it holds.
- **Consequence outside the checks.** The shared brain family's `<default>`
  entry is also what the conversion gives the network default biology of
  any HumanBrain 0.04 config. Two kinds of network get 0.5905 for the
  network default and for every type added after load:
  - a template config whose clumping types are added after load (the
    tenant startup template);
  - a new human network built from `NetworkConfig::default()` under the
    block.
  - If amendment 3 passes, this needs a decision before deploy.
- **The saturated NAO L0s move from about -9 % to about -6 %.**
- **The `zebrafish_0` output does not follow L0.** L0 moves from -8.3 % to
  -6.2 %, but the output rises from +30.6 % to +33.3 % (pre-registered
  risk).
- **C. elegans is now above legacy on the fit seed** (hidden +12 to +16 %).
  Check B uses the scripted protocol, which amendment 2 found deeper than
  the fit seed in the other direction.

**Code and binaries.**
- The code is `6d515263`: the table, `isi_fit.py`, the configs and tests.
- The validation binaries (`~/.cache/aarnn-nmda-retune/bin6`, sha256):
  - `output_silence_probe` `4a780c61cfa771c8...`;
  - `celegans_depth_probe` `343218999330fe72...`;
  - `nmda_retune_configs` `b2625701516644ba...`.
- They were built from the working tree whose `src/` and `examples/`
  equal `6d515263` except for three tests, which were edited after the
  build and do not enter the binaries.

**Tests.**
- `cargo test --lib` for `nmda`, `dynamics`, `neuron_kernels`,
  `mg_block` and `config::tests`: 53 passed, including the 12
  `nmda_retune` tests.
- Three `nmda_retune` tests asserted amendment 2's values and were updated:
  - the network default now has its own entry;
  - a profile type's ratio is now below 0.3, not 0.2;
  - a save/load equality no longer depends on serde_json reading a float
    back to the last ulp.
- The first test run reused a stale test binary from another worktree
  that shared the target directory. It was deleted and rebuilt before the
  run reported here.

**Repository configs.**
- The five configs were rewritten from their state before the retune.
- Only the NMDA ratios change against amendment 2, and they reload
  unchanged (`nmda_retune_configs` reports the gate field and the fitted
  ratios).

---

## Amendment 3 results

**Outcome (11 Dec 2026): the refit fails, so the release is not
recommended.**
- **Check A, the shared brain, fails** on criterion 2 (`uniform`: L1
  +15.1 %) and on criterion 4 (newborn balance, under both `uniform` and
  `sparse_a`). The closed loop raised every shared-brain
  ratio. L0 now fires 9 % and L1 15 % above legacy, and the output stage's
  drive is negative in every seed. The output was silent in every run of
  both arms, so criterion 1 held only trivially.
- **`zebrafish_0` fails Check D** on its output stage (+24.1 %; L0 -5.3 %).
- **What passes:**
  - both C. elegans networks (hidden +11-12 %, output +3.5-4.3 %; amendment
    2 failed `celegans_0` at -16.4 %);
  - the three NAO networks (L0 -5.1 to -6.4 %; amendment 2 -8.3 to -8.8 %);
  - the designed circuits.
- Every upstroke step crossed the peak in every output-silence run.

**Runs.**
- 11 Dec 2026, 19:20:42 to 21:43:32 UTC, on the laptop, with at most two
  probe processes at a time.
- Code `6d515263` and binaries `bin6` (pre-registered in the fit record).
- The snapshot copy was checked again before the runs (sha256
  `b373f6aa50f74fe2...`).
- Data: `nmda-mg-block-retune/amend3/`.

### Check A: production shared brain (retuned + failed: criteria 2 and 4)

Stage 1: pattern `uniform`, seeds 1-3 x 2 arms, warm-up 1200 + measured 300
steps; all six runs completed (19:20-20:54 UTC, 15-17 min each).

| series | legacy per seed | retuned per seed | legacy mean | retuned mean | change | inside legacy range | criterion 2 |
|---|---|---|---|---|---|---|---|
| L0 (3 154-3 157 cells) | 60.80, 61.95, 61.90 | 67.34, 66.95, 67.41 | 61.55 | 67.23 | +9.2 % | no | pass |
| L1 (6 499-6 502 cells) | 1.847, 1.970, 2.282 | 2.491, 2.348, 2.182 | 2.033 | 2.340 | **+15.1 %** | no | **fail** |
| output (16 cells) | 0, 0, 0 | 0, 0, 0 | 0 | 0 | equal | yes | pass |

| criterion | result |
|---|---|
| 1. output never silent where legacy fires | pass, but only trivially: the legacy output stage fired in none of the three seeds this time (amendment 2's legacy arm fired on two of the same seeds; the legacy arm is not reproducible across builds and processes) |
| 2. rates within +/-15 % or inside the legacy range | **fail**: L1 +15.1 %, above the legacy range |
| 3. numerical health | pass: no non-finite potential; L0 saturated fraction 0.017-0.021 legacy, 0.002-0.003 retuned; every upstroke step crossed the peak; lowest potential -106.9 to -109.1 mV legacy, -108.9 to -114.4 mV retuned; 0.9-1.0 % of cell-steps below -90 mV retuned (legacy 0.4-0.6 %) |
| 4. growth balance | **fail**: L0 3.00 in [1, 3] passes; L1 3.67 outside [4, 6]; left 5.00 outside [6, 7]; right 1.67 outside [0, 0] |

Output stage per seed. The mean drive is the mean synaptic current into
the output cells.

| seed | arm | output Hz | mean drive | output weights before -> after | AMPA state | NMDA state | GABA state |
|---|---|---|---|---|---|---|---|
| 1 | legacy | 0 | -0.007 | 90.3 -> 88.3 | 0.128 | 0.233 | 0.368 |
| 1 | retuned | 0 | -0.689 | 90.3 -> 79.4 | 0.034 | 0.800 | 0.944 |
| 2 | legacy | 0 | 0.339 | 90.3 -> 88.5 | 0.151 | 0.498 | 0.317 |
| 2 | retuned | 0 | -0.665 | 90.3 -> 80.9 | 0.029 | 0.838 | 0.927 |
| 3 | legacy | 0 | 0.517 | 90.3 -> 98.0 | 0.262 | 0.498 | 0.249 |
| 3 | retuned | 0 | -0.924 | 90.3 -> 80.7 | 0.022 | 0.588 | 1.102 |

- **Every shared-brain ratio went up.** The longer windows and the closed
  loop raised them from about 0.15 (amendment 2) to 0.17-0.24, and the
  output stage's to 0.59. The hidden layers became more excitable: L0 +9 %
  and L1 +15 %, against -1.5 % and -5.0 % in amendment 2. This is the
  fit seed's trend carried over (fit record: +6.6 % / +11.5 % at `r_1`).
- **The output stage is pushed down from both sides.**
  - It gets three to four times legacy's GABA (0.93-1.10 against
    0.25-0.37), because the hidden layers fire more.
  - At a ratio of 0.59 its AMPA share is 55 % of legacy's, and its AMPA
    state is a fifth of legacy's.
  - The drive is negative in every seed, and plasticity depresses its
    weights (90.3 -> 79-81, where legacy keeps or potentiates them).
  - The closed loop matched its NMDA charge by trading away AMPA. That is
    the limit of matching NMDA alone at ratios far above legacy's.
- L1's mean synaptic drive is also negative under the refit (-0.14 to -0.22,
  legacy 0.89-1.03), yet it fires more, with a similar silent fraction
  (0.80-0.83, legacy 0.74-0.83).
- Newborns shift towards the right hemisphere (right 1-3 per run against 0
  under legacy).

Stage 2: pattern `sparse_a`, same design. All six runs completed
(20:37-21:43 UTC), so it counts. It fails criterion 4 as well.

| series | legacy per seed | retuned per seed | legacy mean | retuned mean | change | criterion 2 |
|---|---|---|---|---|---|---|
| L0 | 61.55, 61.74, 61.33 | 67.04, 67.31, 67.24 | 61.54 | 67.19 | +9.2 % | pass |
| L1 | 2.008, 2.363, 2.102 | 2.436, 2.300, 2.381 | 2.157 | 2.372 | +10.0 % | pass |
| output | 0, 0, 0 | 0, 0, 0 | 0 | 0 | equal | pass |

- Criteria 1 and 2 pass; criterion 1 again only trivially (legacy silent).
- Criterion 3 passes: every upstroke crossed; lowest potential -108.5 to
  -109.1 mV.
- **Criterion 4 fails.** L0 newborns 2.67 lie outside [3, 4] and L1 4.33
  outside [3, 4]. Left 6.33 and right 0.67 lie inside the legacy range.
- The output stage looks as in stage 1. Its drive is -0.64 to -0.70
  (legacy 0.06 to 0.47), its GABA state 0.90-0.97 (legacy 0.26-0.38), its
  AMPA state 0.03 (legacy 0.13-0.29), and its weights fall 90.3 -> 79-81.

### Check B: C. elegans (frozen retuned + passed; `celegans_0` retuned + passed)

Depth probe, scripted protocol, 4000 ms, seeds 7, 11 and 13 (identical, as
before), depths 5 and 3 (identical). Data: `amend3/check_b_celegans/`.

| network | arm | hidden Hz | output Hz | silent / saturated hidden | synchronous frames | non-finite | V range (mV) |
|---|---|---|---|---|---|---|---|
| frozen | legacy | 4.99 | 14.54 | 0.007 / 0 | 0 | 0 | -185.0 to 29.98 |
| frozen | retuned | 5.54 (+11.0 %) | 15.16 (+4.3 %) | 0.007 / 0 | 0 | 0 | -185.0 to 29.99 |
| webots (`celegans_0`) | legacy | 5.00 | 15.29 | 0.007 / 0 | 0 | 0 | -185.0 to 30.00 |
| webots (`celegans_0`) | retuned | 5.60 (+12.0 %) | 15.82 (+3.5 %) | 0.010 / 0 | 0 | 0 | -185.0 to 29.99 |

- Both pass every criterion. The 50 ms window and the closed loop raised
  the muscles to 0.275 and the cholinergic motor neurons to 0.261.
  `celegans_0`'s muscle output moved from -16.4 % (amendment 2) to +3.5 %.
- The hidden layer is now 11-12 % above legacy, inside the limit but on the
  other side. On the fit seed it was +12 to +16 %.
- As before, the depth probe reaches the -185 mV floor in both arms, legacy
  included.

### Check C: designed circuits with growth on (retuned + passed)

Output-silence probe, `--set growth_enabled=true` in both arms, five
patterns, seeds 1-3, 1000 + 4000 steps. Data: `amend3/check_c_designed/`.
All four circuits pass every criterion. Their family is not measured, so
their conversion is round 1's band rule, unchanged.

| network | hidden rate | output rate (legacy = retuned at 0.1 Hz) | newborns per run (both arms) | identical pattern runs |
|---|---|---|---|---|
| `nao_teach_1` | 0.013 Hz | 217.4 Hz | 4 (2 left, 2 right) | 15 of 15 |
| `d1_mod` | 0 Hz | 65.9-91.0 Hz | 4 | 0 of 15 (currents differ in the last digits) |
| `d1_nonmod` | 0 Hz | 69.4-81.0 Hz | 4 | 0 of 15 |
| `gnatc` | 0 Hz | 65.1-89.3 Hz | 4 | 0 of 15 |

### Check D: fleet networks (`nao_0`, `nao_webots_body`, `nao_plus_body` retuned + passed; `zebrafish_0` retuned + failed)

Output-silence probe, `uniform` 20 Hz, seeds 1-3, 1000 + 250 steps. Data:
`amend3/check_d_fleet/`.

| network | series | legacy per seed | retuned per seed | legacy mean | retuned mean | change | criteria 1-4 |
|---|---|---|---|---|---|---|---|
| `nao_0` | L0 | 197.3, 198.9, 199.4 | 187.7, 189.6, 188.2 | 198.5 | 188.5 | -5.1 % | pass |
| `nao_webots_body` (#128) | L0 | 199.1, 199.9, 199.9 | 188.0, 187.2, 185.6 | 199.7 | 187.0 | -6.4 % | pass |
| `nao_plus_body` (#129) | L0 | 197.6, 201.2, 196.7 | 187.0, 187.2, 187.9 | 198.5 | 187.4 | -5.6 % | pass |
| all three | L1-L3, output | 0 | 0 | 0 | 0 | equal | pass |
| `zebrafish_0` | L0 | 178.8, 179.7, 179.2 | 169.5, 169.9, 169.8 | 179.2 | 169.7 | -5.3 % | pass |
| `zebrafish_0` | output | 5.00, 5.13, 3.38 | 5.75, 5.25, 5.75 | 4.50 | 5.58 | **+24.1 %** | **fails 2** |

- **NAO networks pass, closer than amendment 2.** L0 is at -5.1 to -6.4 %,
  against -8.3 to -8.8 % in amendment 2 and -20.8 % in round 1.
  - Saturated fraction 0.333-0.348 in both arms.
  - 5 L0 newborns per run, all left, in both arms.
  - Every upstroke crossed.
  - 3.0-3.2 % of cell-steps below -90 mV retuned (legacy 0); lowest
    potential -106.6 mV.
- **`zebrafish_0` fails criterion 2 on its output stage again.** Its output
  is +24.1 %: 16-20 active output cells under legacy, 21-23 retuned. L0
  passes at -5.3 % (amendment 2: -8.1 %). The output still does not follow
  L0 (amendment 2: L0 -8.1 % with output +33.3 %).
  - 29 % of its cell-steps lie below -90 mV under the block (legacy none;
    amendment 2 27 %). No cell reaches the floor (lowest -106.2 mV), and
    every upstroke crosses.

### Verdicts (amendment 3)

| network | verdict | failed criteria / notes |
|---|---|---|
| Shared brain `neuralmimicry-shared-snn` (Check A) | **retuned + failed** | criterion 2 (`uniform` L1 +15.1 %, above the legacy range) and criterion 4 (`uniform`: L1 newborns 3.67 vs [4, 6], left 5.00 vs [6, 7], right 1.67 vs [0, 0]; `sparse_a`: L0 2.67 vs [3, 4], L1 4.33 vs [3, 4]). L0 +9.2 % in both patterns; output silent in both arms; output drive negative in every retuned run. |
| C. elegans frozen (Check B) | **retuned + passed** | hidden +11.0 %, output +4.3 % |
| `celegans_0` (Check B) | **retuned + passed** | hidden +12.0 %, output +3.5 % (amendment 2: -16.4 %) |
| Designed circuits `nao_teach_1`, `d1_mod`, `d1_nonmod`, `gnatc` (Check C) | **retuned + passed** | output rates equal to 0.1 Hz; band rule, unchanged |
| `nao_0` (Check D) | **retuned + passed** | L0 -5.1 % |
| `nao_webots_body` (#128, Check D) | **retuned + passed** | L0 -6.4 % |
| `nao_plus_body` (#129, Check D) | **retuned + passed** | L0 -5.6 % |
| `zebrafish_0` (Check D) | **retuned + failed** | criterion 2: output +24.1 % (L0 -5.3 % passes); 29 % of cell-steps below -90 mV |
| `drosophila_banc_0`, `drosophila_fafb_0` | **not run** | band rule, unchanged |
| Tenant startup template | not run | gets the shared brain family's `<default>` 0.59 for its default and every clumping type (fit record) |

**Release decision under the pre-registered rule: not recommended.**
Check A fails, and so does `zebrafish_0`. Nothing was deployed. Production
keeps 388aa55 and the legacy gate; #134 (open) makes the legacy gate the
default.

**What amendment 3 shows** (any further iteration would need its own
pre-registered amendment):
- **The closed loop and the longer windows fixed what they targeted outside
  the shared brain.**
  - C. elegans now passes, from -16.4 % to +3.5 % on the muscles.
  - The saturated NAO L0s moved from about -8.5 % to about -5.7 %.
  - Two half steps converged for every entry except the shared brain's
    output stage.
- **In the shared brain they overshoot.** Raising every ratio there makes
  the hidden layers more excitable. That inhibits the output stage, whose
  own closed loop then chases its lost input with a ratio of 0.59, which
  cuts its AMPA share. Per-type matching treats each type in isolation; in
  a recurrent E/I network the types' errors are not independent.
  - Amendment 2's ratios kept the hidden layers within 5 % but starved the
    output stage.
  - Amendment 3's raise the hidden layers above the limit.
  - Neither keeps the shared brain's output stage.
- **Matching NMDA alone has a limit.** A ratio far above legacy's moves
  charge from AMPA to NMDA. Under the block that changes the timing of the
  excitation as well as its size.
- **`zebrafish_0`'s output does not follow L0 under either refit.** It rose
  with L0 at -8.1 % and at -5.3 %. Its output gain floor rescales the
  output to a fixed peak, so it responds to the pattern of L0's activity,
  not its level. Its L0 spends 27-29 % of the time below -90 mV under the
  block, against none under legacy.
- **The step-gate fix holds in every run** and is split into its own PR.

### Kept for the next iteration (amendment 3)

These are on the laptop in `~/.cache/aarnn-nmda-retune/`, not in the
repository:
- `bin6/`: the validation binaries built from `6d515263`, with
  `SHA256SUMS`. `bin5/` and older are kept as before.
- `out4/`: the closed-loop fit runs, with full voltage histograms.
- `out5/`: the validation runs.
- `amend3/`: ratio files for every closed-loop step (`r0/`, `r1/`,
  `table_s1/`, `table_s2/`), the job lists, `fitrec.py`, `mktable.sh` and
  `inserttable.py`.
- `snap/shared.snapshot.json`: kept because Check A failed again.

Deleted: the compile cache `~/.cache/aarnn-targets/nmda-retune3`.

---

## Amendment 4: network-level fit

Status: **pre-registration**, written 11 Dec 2026 (from about 21:55 UTC),
before any amendment-4 search or validation run. The commit that adds this
section is pushed to the side branch `qa/nmda-amend4-prereg` for an
external timestamp. The owner chose this option on 11 Dec, about 21:50 UTC:
the ratios are fitted jointly per network, with the network's layer balance
as the target, instead of per-type charge matching in isolation. Everything
above is unchanged.

What was looked at before writing this:
- the results of rounds 1-3 above;
- **the legacy arm against itself.** Amendments 2 and 3 each ran the legacy
  arm of Check A (`uniform`, seeds 1-3) and of `zebrafish_0`, with
  different builds whose legacy code path is identical. Scored with the
  Check A criteria, one legacy arm against the other:

  | network | comparison | criterion 1 | criterion 2 | criterion 4 |
  |---|---|---|---|---|
  | shared brain | amendment 3's legacy runs as "retuned" against amendment 2's | **fails** (seed 2: 3.125 Hz -> 0; seed 3: 0.417 Hz -> 0) | passes (L1 -13.0 %) | **fails** (left 6.67 vs [5, 6]; right 0 vs [1, 2]) |
  | shared brain | amendment 2's against amendment 3's | passes | **fails** (L1 +15.0 %; output 0 -> 1.18 Hz) | **fails** (left 5.33 vs [6, 7]; right 1.33 vs [0, 0]) |
  | `zebrafish_0` | either way | passes | passes (output +9.1 %) | passes |

  **The legacy arm does not pass Check A against itself.** The probe is not
  reproducible across processes. The output stage is near all-or-none per
  seed, the newborn counts are small integers, and L1 moves by up to 23 %
  between two runs of the same seed. A retune that matched legacy exactly
  would therefore fail criteria 1, 2 (L1) or 4 often by chance. The
  criteria stay unchanged as instructed; this caveat is part of the verdict.

### Parameter space (fixed here)

Only NMDA ratios move. [Mg2+], slope, reversal, kinetics, gains, weights,
GABA and thresholds are unchanged; there is no per-type gain; growth stays
on as stored; the step gate stays.

- **Base point.** Each type's open-loop ratio `r_0` from amendment 3:
  - the type's measured charges at its interspike-interval window;
  - all-step charges for rarely firing types and the network default;
  - no closed loop.
- **Group factors.** A ratio is `r_0 x s_group`, bounded to [0.10, 0.40].
  The fit moves one factor per functional group, so the measured per-type
  differences within a group are kept.
- **Shared brain** (HumanBrain 0.04), three factors:
  - `s_E`, excitatory: `L2_3_Pyramidal`, `L5_Pyramidal`,
    `L6_Corticothalamic`, `Pyramidal`;
  - `s_I`, inhibitory: `PV_Interneuron`, `SOM_Interneuron`,
    `VIP_Interneuron`, `Interneuron`;
  - `s_D`, the network default biology `<default>`. In the shared brain
    this is the output stage, whose cells are untyped.
- **`zebrafish_0`** (ZebraFish 0.025), two factors:
  - `s_E`: `Sensory`, `Motor` (L0 and the output stage share `Motor`);
  - `s_I`: `Interneuron`.
- **Design and selection box (no extrapolation).**
  - Shared brain: `s_E` in [0.80, 1.00], `s_I` in [0.85, 1.15], `s_D` in
    [0.75, 1.25].
  - `zebrafish_0`: `s_E` in [1.00, 1.30], `s_I` in [0.85, 1.15].
  - The boxes were chosen from rounds 2 and 3:
    - The shared brain's hidden layers were at legacy with factors near
      (0.83, 0.9) and 9-15 % above it near (1.1, 1.1).
    - The zebrafish output fell from +106 % to +33 % to +24 % as its
      excitatory ratios rose from factors about 0.77 to 1.01 to 1.08.
- **The network default and templates.**
  - The shared brain's `<default>` is `0.2083 x s_D`, so it lies in
    [0.156, 0.260]. No closed-loop value can become the default; amendment
    3's 0.59 is outside the box.
  - That value is also what a HumanBrain 0.04 template gives the types its
    clumping design adds after load. A profile-built network gives named
    types their own table entries.
  - Families without a `<default>` entry (zebrafish, NAO, C. elegans) take
    `*` for the default.
  - `*` (types with no cells in the fit runs) is `r_0(*)` unscaled for the
    shared brain (0.1700) and the zebrafish (0.2361).
- **Other families.**
  - **NAO and C. elegans keep amendment 3's table entries unchanged.**
    They passed every criterion under amendment 3, and their results did
    not depend on the shared brain or zebrafish entries.
  - The designed circuits, flies and hexapod keep the band rule.
  - Every family is validated again.

### Objective (fixed here)

**Conditions.** Each family has three fit conditions, with seeds disjoint
from every validation seed (1-3, and 7, 11, 13):
- shared brain: (101, `uniform`), (102, `uniform`), (103, `sparse_a`), at
  1200 + 300 steps;
- `zebrafish_0`: 101, 102 and 103, all `uniform`, at 1000 + 250 steps.

**Legacy reference.** Two legacy replicates per condition, six runs per
family. The reference for an observable is the mean of the two
replicates.

**Observables, and per run `y` against that condition's reference.**

| observable | `y` | scale | weight |
|---|---|---|---|
| L0 rate | ln(cand / leg) | ln 1.15 | 1 |
| L1 rate (shared brain) | ln(cand / leg) | ln 1.15 | 1 |
| output rate, shared brain | cand - leg (Hz) | max(0.5 Hz, SD of the six legacy runs) | 1 |
| output rate, `zebrafish_0` | ln(cand / leg), floored at 0.125 Hz | ln 1.15 | 1 |
| output drive (mean synaptic current into the output cells) | cand - leg | max(0.1, SD of the six legacy runs) | 1 (shared brain), 0.5 (zebrafish) |
| output AMPA state (shared brain) | ln ratio | ln 1.5 | 0.5 |
| output effective NMDA (shared brain) | ln ratio | ln 1.5 | 0.5 |
| output GABA state (shared brain) | ln ratio | ln 1.5 | 0.5 |
| newborns in L0, L1, left and right (shared brain) | cand - leg | 1 newborn | 0.25 each |

The effective NMDA is the output type's NMDA state under legacy, which is
gated at deposit, and the state times the gate's time mean under the block.

**Model.** For each observable, `y` is fitted by ordinary least squares
over all candidate runs of the family:
- an intercept;
- linear and pure quadratic terms in `x_k = ln s_k`;
- condition fixed effects.

The prediction at θ averages the condition effects.

**The objective** is `J(θ) = sum_o w_o (ŷ_o(θ) / scale_o)²`.

**Health.** Any candidate run with a non-finite potential, or with a
saturated fraction more than 0.02 above its reference, excludes the
selection box within half a design step of its point.

### Search method, budget and stopping rule (fixed here)

**Design.** A full factorial; each point is run on two of the three
conditions, rotated so that point `i` gets conditions `i mod 3` and
`(i + 1) mod 3`.
- Shared brain: 3 x 3 x 3 = 27 points, levels `s_E` {0.80, 0.90, 1.00},
  `s_I` {0.85, 1.00, 1.15}, `s_D` {0.75, 1.00, 1.25}. That is 54 runs,
  plus 6 legacy.
- `zebrafish_0`: 4 x 4 = 16 points, levels `s_E` {1.00, 1.10, 1.20, 1.30},
  `s_I` {0.85, 0.95, 1.05, 1.15}. That is 32 runs, plus 6 legacy.
- Binary: amendment 3's `output_silence_probe` (`bin6`, `4a780c61...`) with
  explicit ratio files. No rebuild is needed during the search.

**Selection.**
- θ* minimises the fitted `J` on a 0.01 grid inside the box.
- Among grid points with `J` at most `1.05 J_min + 0.05`, the one closest
  to the base point (smallest `sum (ln s_k)²`) is chosen.

**Stopping.** The design is fixed. No adaptive step, no further runs and
no change of the selection after the search. If a run fails, it is
repeated once, then left out.

**Budget, on the laptop.**

| item | count | duration | slot-hours |
|---|---|---|---|
| shared-brain runs | 60 | about 16 min | about 16 |
| zebrafish runs | 38 | about 9.5 min | about 6 |
| build and tests of the validation binaries | | | about 0.5 |
| validation | | | about 5 |
| **total** | | | **about 27.5** |

**Scheduling.**
- Two slots run until 02:30 UTC. The second slot starts no new job after
  02:10 or before 08:30, so from 02:30 to 08:30 at most one job runs.
- Every job runs at nice 10.
- Expected end of validation: about 16:00 UTC on 12 Dec, within the 24 h
  window.

**Output.** The table gets `r_0` with the group factor as its correction.
The field `closed_loop` is renamed `correction`; it is still amendment 3's
closed loop for NAO and C. elegans. The script is
`scripts/network_fit.py`; the candidate and legacy runs are committed,
slimmed.

### Validation design (fixed here)

Unchanged from amendment 3:
- Checks A-D, with the same networks, patterns, seeds (A, C and D seeds
  1-3; B seeds 7, 11 and 13), lengths, criteria and verdict rule.
- Every arm runs again with one new build.
- Check A stage 2 (`sparse_a`) runs if time remains and counts only if
  all six of its runs complete.

**Calibration, reported but outside the verdict.** This validation's
legacy arm is the third independent legacy arm on seeds 1-3. The three
legacy arms are scored pairwise with the Check A criteria to show how often
legacy fails against itself.

**Expected risks.**
- **Noise.** Criteria 1, 2 (L1) and 4 can fail by chance, as above.
- **Model fit.** The response surface may not reach an optimum that
  satisfies every observable at once. Hidden rates and output drive may
  pull in different directions.
- **Zebrafish output.** It may not follow L0 inside the box.

### Amendment 4 addendum: shared-brain Check A against legacy's own spread (fixed here)

Status: **pre-registration addendum**, written 11 Dec 2026 from about 22:30
UTC, after the owner's decision at about 22:25 UTC, and before any
amendment-4 validation run. The search runs had started; they do not use
these criteria.

**Why.** The shared brain's legacy arm fails its own Check A. Three legacy
arms exist on seeds 1-3 (`uniform`, 1200 + 300 steps, the same snapshot
copy `b373f6aa...`). Their code paths for the legacy gate are identical:
- round 1 is built from `b401f726`;
- amendment 2 is built from `8652f8b6`;
- amendment 3 is built from `6d515263`.

`git diff b401f726 6d515263` touches only the Mg2+ block, the conversion
and the probe's recording. Scored with the fixed criteria, arm against
arm, **all six ordered pairs fail**:

| reference | tested | criterion 1 | criterion 2 | criterion 3 | criterion 4 |
|---|---|---|---|---|---|
| round 1 | amendment 2 | pass | **fail** (out +240 %) | pass | pass |
| round 1 | amendment 3 | **fail** (s2, s3) | pass | pass | **fail** (left, right) |
| amendment 2 | round 1 | pass | pass | pass | **fail** (L0) |
| amendment 2 | amendment 3 | **fail** (s2, s3) | pass | pass | **fail** (left, right) |
| amendment 3 | round 1 | pass | **fail** (out +inf) | pass | **fail** (L0, L1, left, right) |
| amendment 3 | amendment 2 | pass | **fail** (L1 +15.0 %, out +inf) | pass | **fail** (left, right) |

The same holds within one build and one seed. The two amendment-4
legacy references of fit seed 101 (`bin6`) fire their output at 0 and
2.71 Hz.

The other networks are reproducible. Their legacy arms of amendments 2
and 3 pass criteria 1, 2 and 4 against each other:
- `zebrafish_0`;
- `nao_0`;
- `nao_webots_body`;
- `nao_plus_body`. Its own legacy arm has a layer mean of 200 Hz or more at
  seed 2, so it fails criterion 3 on its own.

So criteria 1, 2 (output; L1 at the margin) and 4 are noise-dominated on
the shared brain. Criterion 3 is not.

**Legacy replicates.** Every legacy-arm run of Check A on this snapshot
copy counts as one replicate:

| pattern | round 1 | amendment 2 | amendment 3 | this validation | replicates per seed |
|---|---|---|---|---|---|
| `uniform` | seeds 1-3 | seeds 1-3 | seeds 1-3 | legacy arm, seeds 1-3 | 4 |
| `sparse_a` (stage 2) | seed 1 | seed 1 | seeds 1-3 | legacy arm, seeds 1-3, plus a second fresh legacy run on seeds 2 and 3 | seed 1: 4; seeds 2 and 3: 3 |

Stage 2 therefore has 8 runs. It counts only if all 8 complete.

A pattern is scored only if every seed has at least three replicates.

**How the spread is computed.** This is `scripts/noise_calibrated.py`,
committed with this addendum. For each series `o`:
- `m_o` is the mean over seeds of the mean of that seed's legacy
  replicates;
- `y_o` is the mean over seeds of the retune;
- `spread_o` is the mean over seeds of (maximum - minimum) of that seed's
  replicates.

`spread_o` is the largest difference between the seed means of any two
legacy arms that can be assembled from the replicates, taking one replicate
per seed. It is the maximum pairwise legacy-vs-legacy deviation of the
quantity the criteria test.

**Noise-calibrated criteria (shared brain, Check A).**
- **Criterion 1.** A seed fails only if every legacy replicate fires
  there and the retune is silent.
  - Silent means 0 output spikes in the 300 measured steps.
  - Firing means at least one spike. One spike from the 16 output cells
    over 0.3 s is 0.208 Hz, the smallest non-zero rate.
- **Criterion 2.** `|y_o - m_o| <= max(0.15 m_o, spread_o)` for L0, L1 and
  the output rate.
  - Rates are compared in absolute Hz, so silent runs enter as 0 Hz and no
    ratio of zeros arises.
  - Where legacy's spread is below 15 % (L0: about 0.7 Hz on 62 Hz), the
    fixed threshold applies unchanged. Only noise-dominated series widen.
- **Criterion 3.** Unchanged (non-finite steps, layer mean of 200 Hz or
  more, saturated fraction more than 0.02 above legacy). The reference is
  the pooled legacy mean.
- **Criterion 4.** `|y_o - m_o| <= max(spread_o, 1/3)` for newborns in L0,
  L1, left and right. 1/3 is one newborn at one of three seeds, the
  resolution of the count.

**Scope.** These criteria apply only to the shared brain's Check A. Checks
B, C and D, including `zebrafish_0` and the NAO networks, keep the fixed
criteria, since their legacy arms pass against each other.

**Reporting.**
- Both scorings appear side by side:
  - the fixed criteria, as before: this validation's legacy arm against
    its retuned arm, `analyse.py`;
  - the noise-calibrated criteria.
- **The noise-calibrated scoring decides the shared brain's Check A
  verdict.**
- Every complete legacy arm is also scored against the remaining
  replicates (leave one out, report only).

**Disclosure: how lenient this is.**
- Applied for information to amendment 3's retune on `uniform`, against
  the three existing legacy arms, **all four calibrated criteria pass**:
  - L0 +5.5 Hz, against a tolerance of 9.3 Hz;
  - L1 +0.17 Hz, against 0.38 Hz;
  - output 0 Hz, against 0.51 ± 1.18 Hz;
  - every newborn series within 1.33.
- Its `sparse_a` runs cannot be scored, because seeds 2 and 3 have one
  replicate each.
- These criteria cannot detect an output stage that is silent on every
  seed, because one legacy arm was silent on every seed.
- They detect only seed-mean shifts larger than about the per-seed
  replicate range: about 17 % for L1, about 1.2 Hz for the output, and
  about 1.3 for each newborn series.
- The output-stage drive and its AMPA/NMDA/GABA composition are not Check A
  criteria. They are reported next to the verdict.

**The owner's question (fixed here).** "Does the shared brain reach
biological NMDA ratios with function inside the noise-calibrated
criteria?" The answer is **yes** only if both of these hold:
- **(a) Function.** The shared brain's Check A passes under the
  noise-calibrated criteria: stage 1, and stage 2 if it counts.
- **(b) Biological ratios.** Every converted shared-brain ratio (each
  table type, `<default>` and `*`) lies inside the range of converted
  ratios of the biologically grounded families in this amendment:
  - the NAO fleet (HumanBrain 0.06) and C. elegans, both unchanged, which
    together span 0.1375-0.3333;
  - the refitted zebrafish.

Reported whatever the answer, as evidence on the shared brain's
construction:
- **Legacy run-to-run spread on seeds 1-3, per network.** This covers the
  shared brain, `nao_0`, `nao_webots_body`, `nao_plus_body` and
  `zebrafish_0`, using their legacy arms of amendments 2-4. It gives the
  coefficient of variation of each layer and output rate across
  replicates at a seed, and how often the output is all-or-none across
  replicates.
- **Legacy output-stage drive per cell.** The net drive and the AMPA, NMDA
  and GABA state means, for the shared brain against the NAO and zebrafish
  output stages.
- **Correction size.** The shared brain's fitted group factors, against the
  closed-loop corrections the NAO fleet and C. elegans needed (0.87-1.16)
  and the zebrafish factors.
- **Fit residual.** The network fit's residual: `J` at θ*, and the
  observables no point in the box matches.

All of this is analysis of the read-only snapshot copy. The live shared
brain and its snapshots are not touched.

### Fit record (amendment 4)

**How the runs were made.**
- Binary: `bin6`'s `output_silence_probe` (`4a780c61...`), with explicit
  ratio files.
- Settings: `NM_DISABLE_OPENCL=1 NM_MORPHO_ASYNC=1`, growth on as stored,
  every run at nice 10.
- Two slots ran from 21:59 to 02:14 UTC. One ran from 02:14 to 08:30, while
  the second slot held. Two ran again from 08:30 until 12:52.
- The scripts and the condition rotation were committed (`4713201d`,
  22:01 UTC) before the first candidate run started at 23:26.
- **All 12 legacy references and all 86 candidate runs completed.** None
  failed, none was retried, and no run tripped the health exclusion.
- Records (slimmed): `nmda-mg-block-retune/amend4/fit/`. It holds
  `ref_*`, `cand_*`, the ratio file of every design point, `design_*.json`
  and the fit outputs `fit_shared.json` and `fit_zf.json`.

**Legacy references.** Mean of the two replicates per condition:

| network | seed | L0 (Hz) | L1 (Hz) | output (Hz), replicates | output drive | newborns L0 / L1 / left / right |
|---|---|---|---|---|---|---|
| shared brain | 101 `uniform` | 61.52 | 2.285 | 0, 2.71 | 0.551 | 3.5 / 3.5 / 5 / 2 |
| shared brain | 102 `uniform` | 61.30 | 2.213 | 0, 0 | 0.209 | 3 / 4 / 4.5 / 2.5 |
| shared brain | 103 `sparse_a` | 61.75 | 2.150 | 1.67, 0 | 0.500 | 3.5 / 3.5 / 5.5 / 1.5 |
| `zebrafish_0` | 101 | 179.22 | | 4.75, 4.38 | 0.872 | none |
| `zebrafish_0` | 102 | 179.13 | | 4.25, 4.13 | 0.941 | none |
| `zebrafish_0` | 103 | 179.17 | | 4.00, 4.50 | 0.442 | none |

The scales taken from the six legacy runs:
- shared brain: output rate 1.074 Hz, output drive 0.225;
- `zebrafish_0`: output drive 0.281.

**Shared brain fit.**

| observable | R² | residual SD | at the base point (s = 1) | at θ* |
|---|---|---|---|---|
| L0 (log ratio) | 0.99 | 0.004 | +0.042 | -0.004 |
| L1 (log ratio) | 0.59 | 0.057 | +0.094 | +0.078 |
| output rate (Hz) | 0.57 | 0.68 | -0.29 | +0.08 |
| output drive | 0.73 | 0.21 | -0.51 | -0.08 |
| output AMPA (log ratio) | 0.63 | 0.34 | -0.39 | +0.06 |
| output effective NMDA (log ratio) | 0.81 | 0.25 | -0.75 | -0.16 |
| output GABA (log ratio) | 0.62 | 0.21 | +0.50 | +0.06 |
| newborns L0 | 0.41 | 0.91 | -0.72 | -0.89 |
| newborns L1 | 0.43 | 0.84 | +0.82 | +0.82 |
| newborns left | 0.37 | 1.03 | +0.50 | +0.78 |
| newborns right | 0.37 | 0.99 | -0.41 | -0.85 |

- `J` is 8.99 at the base point.
- `J_min` is 1.222 at (s_E, s_I, s_D) = (0.80, 1.00, 1.03).
- 141 grid points lie within the tie band (`J` ≤ 1.333). The selection is
  **θ* = (0.80, 1.00, 1.00)**, with `J` = 1.229.
- θ* sits **on the lower bound of `s_E`**. The fitted L1 is still 8 %
  above legacy there and falls with `s_E`. The box allows no lower value,
  as pre-registered.
- Among the design points, the three with `s_E` = 0.80 and `s_I` = 1.00
  have the lowest `J` (1.23, 1.86 and 2.40). The worst points have
  `s_E` ≥ 0.9 with `s_I` = 1.15 (`J` 20-24).
- Under the block, newborns shift from L0 to L1 and from the right
  hemisphere to the left by about 0.8 per run, whatever the factors.

**`zebrafish_0` fit.**

| observable | R² | residual SD | at the base point | at θ* |
|---|---|---|---|---|
| L0 (log ratio) | 1.00 | 0.001 | -0.089 | -0.087 |
| output rate (log ratio) | 0.31 | 0.15 | +0.154 | +0.109 |
| output drive | 0.46 | 0.48 | +0.46 | +0.19 |

- `J` is 2.99 at the base point.
- `J_min` is 1.127 at (s_E, s_I) = (1.00, 1.15). Six grid points lie
  within the tie band, and the selection is **θ* = (1.00, 1.13)**, with
  `J` = 1.230.
- L0 and the output pull in opposite directions in `s_E`:
  - L0 reaches legacy only near `s_E` = 1.3;
  - the output rate rises with `s_E`.

**Resulting table.**
- The new corrections are the group factors. The charges are amendment
  3's.
- Converted ratios (legacy ratio 0.25):

| family | type | ratio |
|---|---|---|
| shared brain | `L2_3_Pyramidal` | 0.1460 |
| shared brain | `L5_Pyramidal` | 0.1317 |
| shared brain | `L6_Corticothalamic` | 0.1456 |
| shared brain | `Pyramidal` | 0.1540 |
| shared brain | `Interneuron` | 0.1840 |
| shared brain | `PV_Interneuron` | 0.1729 |
| shared brain | `SOM_Interneuron` | 0.1690 |
| shared brain | `VIP_Interneuron` | 0.1736 |
| shared brain | `<default>` (output stage) | 0.2083 |
| shared brain | `*` | 0.1700 |
| `zebrafish_0` | `Sensory` | 0.2811 |
| `zebrafish_0` | `Motor` | 0.2543 |
| `zebrafish_0` | `Interneuron` | 0.2142 |
| `zebrafish_0` | `*` | 0.2361 |

- The shared brain's `<default>` ratio is 0.2083, inside the
  pre-registered bounds [0.156, 0.260]. Amendment 3 had set it to 0.5905.

---

## Amendment 4 results

**Code and binaries.**
- The code is `9e4fcaaa` (table, field rename, docs), with `config.json`
  in `617b8eef`.
- The validation binaries (`~/.cache/aarnn-nmda-retune/bin7`, sha256):
  - `output_silence_probe` `16fc89fefcd9931b...`;
  - `celegans_depth_probe` `220b766c6ab5419e...`;
  - `nmda_retune_configs` `6ecb4ee82906fc2b...`.
- They were built with the features above in a fresh target directory.
- `cargo test --lib` for `nmda`, `dynamics`, `neuron_kernels`, `mg_block`
  and `config::tests`: 53 passed, including the 12 `nmda_retune` tests.
- Every arm ran with this one build, from 13:05 to 16:01 UTC on 12 Dec,
  two slots, nice 10. The snapshot copy was unchanged
  (`b373f6aa50f74fe2...`).
- **Repository configs.** Rewritten from their state before the retune.
  Only `config.json` changes against amendment 3 (the shared brain's
  ratios). The NAO and C. elegans configs regenerate byte for byte.

### Check A: production shared brain (retuned + passed under the noise-calibrated criteria; fails the fixed criteria)

Stage 1 (`uniform`) and stage 2 (`sparse_a`) both completed, all 6 + 8
runs, so both count.

**Fixed criteria** (this validation's legacy arm against its retuned arm,
`analyse.py`):

| pattern | series | legacy per seed | retuned per seed | change | ok |
|---|---|---|---|---|---|
| `uniform` | L0 | 61.22, 61.65, 61.45 | 61.30, 61.46, 60.96 | -0.3 % | yes |
| `uniform` | L1 | 1.933, 2.713, 2.276 | 2.320, 2.307, 2.207 | -1.3 % | yes |
| `uniform` | output | 2.083, 3.750, 0.208 | 0.208, 0.208, 0 | -93.1 % | **no** |
| `sparse_a` | L0 | 61.63, 61.97, 61.23 | 61.31, 61.17, 61.38 | -0.5 % | yes |
| `sparse_a` | L1 | 2.239, 1.942, 2.711 | 2.205, 2.256, 2.322 | -1.6 % | yes |
| `sparse_a` | output | 0, 0, 3.333 | 0, 0.417, 0.417 | -75.0 % | yes (inside the legacy range) |

Fixed-criteria verdicts:
- `uniform`:
  - criterion 1 **fails** at seed 3 (legacy 0.208 Hz, retune 0);
  - criterion 2 **fails** on the output (-93.1 %);
  - criteria 3 and 4 pass.
- `sparse_a`:
  - criterion 4 **fails** on L0 newborns (2.33 against [3, 4]);
  - criteria 1, 2 and 3 pass.

**Noise-calibrated criteria** (`noise_calibrated.py`, deciding):

| pattern | series | legacy mean (replicates) | retune mean | deviation | tolerance | ok |
|---|---|---|---|---|---|---|
| `uniform` | L0 (Hz) | 61.642 (4 per seed) | 61.239 | -0.403 | 9.246 (15 %) | yes |
| `uniform` | L1 (Hz) | 2.203 | 2.278 | +0.075 | 0.434 | yes |
| `uniform` | output (Hz) | 0.885 | 0.139 | -0.747 | 2.083 | yes |
| `uniform` | newborns L0 / L1 / left / right | 2.58 / 4.25 / 5.83 / 1.00 | 2.67 / 4.33 / 6.00 / 1.00 | +0.08 / +0.08 / +0.17 / 0 | 1.33 / 1.33 / 1.67 / 1.67 | yes |
| `sparse_a` | L0 (Hz) | 61.597 (4, 3, 3) | 61.287 | -0.309 | 9.239 (15 %) | yes |
| `sparse_a` | L1 (Hz) | 2.198 | 2.261 | +0.063 | 0.497 | yes |
| `sparse_a` | output (Hz) | 0.370 | 0.278 | -0.093 | 1.111 | yes |
| `sparse_a` | newborns L0 / L1 / left / right | 3.22 / 3.67 / 5.39 / 1.50 | 2.33 / 4.00 / 4.67 / 1.67 | -0.89 / +0.33 / -0.72 / +0.17 | 2.00 / 2.00 / 1.33 / 1.00 | yes |

- Criterion 1 passes. No seed has every legacy replicate firing, in either
  pattern.
- Criterion 3 passes: no non-finite step, no layer at 200 Hz or more, and
  no rise in the saturated fraction.
- **All four noise-calibrated criteria pass in both patterns.**

**The output stage, reported next to the verdict.** Means over seeds 1-3,
`uniform`:

| arm | output (Hz) | drive per cell | AMPA state | effective NMDA | GABA state |
|---|---|---|---|---|---|
| legacy, round 1 | 0.347 | 0.474 | 0.241 | 0.510 | 0.284 |
| legacy, amendment 2 | 1.181 | 0.764 | 0.354 | 0.640 | 0.240 |
| legacy, amendment 3 | 0 | 0.283 | 0.180 | 0.410 | 0.311 |
| legacy, amendment 4 | 2.014 | 0.911 | 0.404 | 0.710 | 0.214 |
| retuned, amendment 3 | 0 | -0.759 | 0.028 | 0.207 | 0.991 |
| **retuned, amendment 4** | **0.139** | **0.143** | **0.205** | **0.286** | **0.353** |

- The output drive is positive again in every retuned run (0.32, 0.07,
  0.04 by seed).
- It sits below every legacy arm's mean. The effective NMDA is about half
  of legacy's (0.29 against 0.41-0.71), and the GABA state is a little
  above legacy's range.
- The fit had predicted -15 % for the effective NMDA.
- The output fires one spike at seeds 1 and 2 of `uniform`, and at seeds 2
  and 3 of `sparse_a`.

**Calibration (report only).**
- With four legacy arms on `uniform`, **1 of the 12 ordered legacy-vs-legacy
  pairs passes all four fixed criteria** (amendment 2 as reference against
  amendment 4).
- Every other pair fails criterion 1, 2 or 4. Criterion 3 passes in all
  twelve.
- Leave one out under the calibrated criteria (each arm against the other
  three replicates per seed, whose spread is smaller):
  - amendment 2's arm passes;
  - round 1's arm fails criterion 4 (L0 newborns);
  - amendment 3's arm fails criteria 1 and 4;
  - amendment 4's arm fails criterion 2 (output +1.5 Hz against 1.18).
- Leave one out is not scored on `sparse_a`, because seeds 2 and 3 have
  three replicates.

### Check B: C. elegans (frozen retuned + passed; `celegans_0` retuned + passed)

Identical to amendment 3, as the NematodeWorm entries are unchanged and
the protocol is deterministic:

| network | hidden | output |
|---|---|---|
| frozen, depths 3 and 5 | +11.0 % | +4.3 % |
| `celegans_0`, depths 3 and 5 | +12.0 % | +3.5 % |

All criteria pass.

### Check C: designed circuits with growth on (retuned + passed)

`nao_teach_1`, `d1_mod`, `d1_nonmod` and `gnatc`: output rates are equal
in both arms, and all criteria pass. They use the band rule, which is
unchanged.

### Check D: fleet networks (all retuned + passed)

| network | L0 | output | other criteria |
|---|---|---|---|
| `nao_0` | -5.5 % | silent in both arms | pass |
| `nao_webots_body` | -5.9 % | silent in both arms | pass |
| `nao_plus_body` | -5.6 % | silent in both arms | pass |
| `zebrafish_0` | -8.2 % | +14.0 %, inside the legacy range | pass (amendment 3: output +24.1 %) |

- Every spike upstroke crossed, in every retuned run of A and D.
- Cell-steps below -90 mV under the block:

| network | legacy | retuned |
|---|---|---|
| shared brain | 0.51 % | 0.69 % |
| `nao_0` | 0 % | 3.3 % |
| `zebrafish_0` | 0 % | 27 % (amendment 3: 29 %) |

  This is the after-hyperpolarisation of near-saturated cells under the
  block (amendment 2). It is not a criterion.

### Verdicts (amendment 4)

| network | verdict | notes |
|---|---|---|
| Shared brain `neuralmimicry-shared-snn` (Check A) | **retuned + passed** (noise-calibrated, deciding) | Fixed criteria fail: `uniform` 1 (s3) and 2 (output -93.1 %); `sparse_a` 4 (L0 newborns). L0 -0.3 % / -0.5 %, L1 -1.3 % / -1.6 %. Output weak: 0.14 / 0.28 Hz against a pooled legacy 0.89 / 0.37 Hz. |
| C. elegans frozen (Check B) | **retuned + passed** | hidden +11.0 %, output +4.3 % |
| `celegans_0` (Check B) | **retuned + passed** | hidden +12.0 %, output +3.5 % |
| Designed circuits (Check C) | **retuned + passed** | band rule, unchanged |
| `nao_0`, `nao_webots_body`, `nao_plus_body` (Check D) | **retuned + passed** | L0 -5.5 / -5.9 / -5.6 % |
| `zebrafish_0` (Check D) | **retuned + passed** | L0 -8.2 %, output +14.0 % |
| `drosophila_banc_0`, `drosophila_fafb_0` | **not run** | band rule, unchanged |
| Tenant startup template | not run | gets the shared brain family's `<default>` 0.2083 for its default and every clumping type |

**Release decision under the pre-registered rule: recommended.**
- Check A passes under the noise-calibrated criteria, which decide by the
  addendum, and no network that ran fails.
- Under the fixed criteria Check A would fail, as legacy fails against
  itself in 11 of 12 pairs.
- Nothing was deployed. That decision, and the CI hold, rest with the
  owner.

### The owner's question: biological NMDA ratios with function?

**No, narrowly, by the pre-registered definition.**
- **(a) Function: yes.** The shared brain passes Check A under the
  noise-calibrated criteria in both patterns.
- **(b) Biological ratios: no, by one type.**
  - The biologically grounded families span 0.1375-0.3333:
    - NAO fleet 0.1375-0.3333;
    - C. elegans 0.2069-0.3176;
    - refitted zebrafish 0.2142-0.2811.
  - Nine of the shared brain's ten converted ratios lie inside that range.
  - `L5_Pyramidal` is 0.1317, 0.006 (4 %) below the lowest biological value
    (NAO `Motor`, 0.1375).

**What the evidence says about the shared brain's construction** (analysis
of the read-only snapshot copy; nothing live was touched):
- **Its excitatory cells need less NMDA than biophysical equivalence
  gives.**
  - Holding its hidden layers at legacy needed the excitatory ratios at
    0.80 of the per-type charge match: 0.132-0.154. That is the lowest of
    any family:
    - NAO pyramidal and sensory 0.30-0.33;
    - zebrafish 0.25-0.28;
    - C. elegans 0.21-0.32.
  - Even at the box's lower bound, the fitted L1 stays 8 % above legacy.
    The fit would have gone lower if allowed.
  - The NAO fleet and C. elegans needed corrections of only 0.87-1.16, and
    the zebrafish 1.00-1.13.
  - Its inhibitory cells (0.169-0.184) and its output stage (0.208) sit
    inside the biological range at a factor of 1.
  - This points to recurrent excitation in its hidden layers that is
    strong for its cell types. That is consistent with growth by
    stimulation without a connectome or resets, though this data cannot
    prove the cause.
- **Its legacy behaviour is not reproducible run to run.**
  - Every seed mixes silent and firing outputs across replicates. The
    output's within-seed coefficient of variation is 0.7-1.7.
  - 75 % of L1 cells are silent, and L1 varies by 7 % within a seed.
  - The 16-cell output stage is driven near threshold by a 2.2 Hz L1, so a
    run fires a few spikes or none.
  - The other networks reproduce, but because they are saturated or
    silent:
    - the NAO L0s run at 198 Hz, and their L1-L3 and output are silent in
      every run;
    - the zebrafish L0 runs at 179 Hz.
  - So they are not a reference for working multi-layer function in this
    probe. Their reproducibility comes from saturation, not better
    construction.
- **What no ratio in the box matched.**
  - Under the block, newborns shift by about 0.8 per run from L0 to L1 and
    from right to left at every point.
  - The output's effective NMDA stays below legacy.
  - The fit's residual (`J` = 1.23) comes almost entirely from these two.
- A regrown shared brain under the current growth algorithms and these
  ratios would need its own legacy-free baseline. These criteria compare
  against the old brain's own legacy behaviour.

### Kept (amendment 4)

On the laptop in `~/.cache/aarnn-nmda-retune/`, not in the repository:
- `bin7/` (with `SHA256SUMS`);
- `out6/`: the fit runs;
- `out7/`: the validation runs;
- `amend4/`: the job lists, `slot4.sh`, `apply_table.py`, the build and test
  logs, and `cfg_rows.jsonl`;
- `snap/shared.snapshot.json`: kept for the owner's decision on the shared
  brain.

Deleted: the compile cache `~/.cache/aarnn-targets/nmda-retune4`.
