# AMES: AARNN Morphoelectrical Synthesis

AMES searches for physical implementations of an AARNN structure that keep a validated biological reference. Candidate implementations mix analogue FPAA circuits, digital FPGA logic and software. AMES generates candidates, places them on device models, simulates them, scores them against the reference on stimuli the search never saw, and keeps a Pareto front of fidelity, energy, area, latency and cost.

It lives in the workspace crate `crates/aarnn-ames`, which builds a library and the `ames` binary. It is not a default workspace member and is never linked into the engine. It reads AARNN network JSON and snapshots offline and writes files, so the `Runner` hot path is untouched.

Related documents:

- [gap-assessment.md](gap-assessment.md): what existed, what this phase adds, the AN231E04's real limits, the estate hardware and follow-ups.
- [first-experiment.md](first-experiment.md): spec section 8, with results (SIMULATED).
- [kernel-synaptic-filter.md](kernel-synaptic-filter.md): the engine's AMPA/NMDA/GABA synaptic filter on the AN231E04, with results (SIMULATED).
- [kernel-active-dendrite.md](kernel-active-dendrite.md): the engine's calcium/plateau active dendrite on the AN231E04, with results (SIMULATED).
- [kernel-adaptive-threshold.md](kernel-adaptive-threshold.md): the engine's adaptive threshold and rate homeostasis on the AN231E04, open loop and with a neuron in the loop, with results (SIMULATED).
- [kernel-nmda-gate.md](kernel-nmda-gate.md): the engine's NMDA voltage gate on the AN231E04, how far it departs from the Mg2+ block of real neurons, and a chip design for the biological form, with results (SIMULATED).
- [kernel-stp.md](kernel-stp.md): the engine's short-term plasticity (Tsodyks–Markram) on the AN231E04, and how far the depression-only reduction departs from it, with results (SIMULATED).
- [kernel-gap-junction-field.md](kernel-gap-junction-field.md): the engine's gap-junction coupling and volume-transmission field on the AN231E04, how far they depart from ohmic reciprocal junctions and a cleared field, and where the host is their honest home, with results (SIMULATED).
- [kernel-triplet-scaling-dale.md](kernel-triplet-scaling-dale.md): the engine's triplet metaplastic gain, pair STDP, row-sum scaling and Dale blend on the AN231E04, how far they depart from the triplet rule, synaptic scaling and Dale's principle, and where the host is their honest home, with results (SIMULATED).
- [autonomous-discovery.md](autonomous-discovery.md): how AMES picks, runs, ranks and promotes kernel circuit searches on its own, with the infrastructure it draws on (pool demand, Slurm, Prometheus, Gail, Conductor), the safety rules and the rollout.
- [hub-retention-and-ranking.md](hub-retention-and-ranking.md): the AMES hub gives the rest of the infrastructure only working circuits (the gate per use, on every consumer path, rechecked by consumers); it accounts for the storage circuit permutations and logs take and prunes the least useful only under tight pressure; and it orders the circuit table by a usefulness score (PROPOSED) spread across kernels and circuit types.
- [kernel-soma.md](kernel-soma.md): the engine's Izhikevich soma with its adaptive threshold on the AN231E04, how far it departs from a conductance-based neuron (Pospischil et al. 2008), and that model on chips, with results (SIMULATED).
- [time-multiplex.md](time-multiplex.md): running the six kernels faster than biological time, how many neurons one circuit can serve once state save and restore are costed, and a human-brain bill of materials, with results (SIMULATED).
- [subthreshold-fpaa.md](subthreshold-fpaa.md): the same kernels plus a conductance-based soma as weak-inversion circuits on a floating-gate FPAA (RASP 3.0 class), compared with the AN231E04, with the device fact table and hardware options (SIMULATED).
- [whole-brain.md](whole-brain.md): the whole brain in hardware circuits: where to cut a neuron's circuit on the stimulus path, which stages share exactly, a neuron's kernels fused into one analogue chain judged end to end, synapses, and a bill of materials with a derived chip spec, with results (SIMULATED).

## Pipeline

```text
network JSON / canonical neuron
  -> biological-reference (+ morphology-extractor)   validated, content-hashed, provenance per parameter
  -> electrophysiology-model                          converged 0.05 ms ground truth; engine-step variant (a)
  -> stimulus suites                                  train (search) | held-out (verdicts), disjoint
  -> circuit-generator(genome) -> circuit-ir          vendor-neutral blocks, domains, scales, clocks
  -> fpaa-resource-model (clock plan)                 AN231E04 first, FpaaDevice trait for others
  -> circuit-simulator                                ideal continuous-time | switched-capacitor non-idealities
  -> fidelity-evaluator                               biological verdict + functional verdict, separately
  -> resource-estimator                               chips, I/O, power, energy per biological second, timing, cost
  -> optimisation-engine (NSGA-II, 5 objectives)      checkpointed, resumable, cancellable, deterministic
  -> hardware-compiler                                simulated (full) | AN231E04 (manifests + vendor-tool steps)
  -> phenotype-registry                               versioned, content-addressed, provenance
gnat-analysis: the explorer's GNAT code inside the neuron proposes simplifications; AMES verifies them.
```

## Design rules

- **Two verdicts, never merged.**
  - *Biological fidelity* requires spike timing, somatic and dendritic membrane trajectories, adaptation, the F-I curve, dendritic integration and the perturbation response all to be within tolerance on held-out stimuli.
  - *Functional equivalence* checks only input/output spike behaviour.
  - A circuit that passes only the functional verdict is reported as "functionally equivalent", never as biological mimicry (spec section 6).
  - Thresholds are explicit in `AcceptanceThresholds` and recorded with every verdict.
- **No weighted single score.**
  - The optimiser minimises E_bio, P_energy, A_area, L_latency and C_hardware together.
  - Fidelity is a constraint (constraint modes `biological` and `functional`), not a term to trade off.
  - E_bio is the *worst* normalised biological error, not a weighted sum.
- **Held-out means unseen.** The two suites use disjoint seed namespaces and different stimulus kinds:
  - synaptic drive that is rate-modulated or correlated;
  - unseen current amplitudes;
  - the other branch class for dendritic integration;
  - unseen perturbation phases.

  The optimiser only ever sees the training suite. Every verdict records the suite hash.
- **Honest hardware.**
  - Every device number is SIMULATED unless a hardware-in-the-loop target measured it.
  - Device facts carry a status (verified, secondary, derived, assumed).
  - Backends declare their support level. The AN231E04 backend stops before the bitstream and lists the steps that need the vendor tool.
- **Non-blocking and resilient.**
  - Long searches checkpoint after every generation, with floats stored bit-exactly.
  - A resumed search reproduces the uninterrupted front exactly.
  - SIGINT and SIGTERM stop at the next evaluation.
  - Evaluation threads are bounded, and inputs are bounded (compartments, synapses, stimulus length and file sizes).
  - Errors are typed (`AmesError`). Bad input never panics.
- **Deterministic from a seed.** Stimuli, device mismatch, noise, GNAT calibration and the search all derive their randomness from `(seed, tag)` with SplitMix, independent of thread scheduling.
- **Reuse the engine; never copy it.**
  - Parameters come from `AarnnBioParams`, `NetworkConfig`, the engine's biomimicry preset, `IzhikevichParams::from_preset` and `compute_delay_and_attenuation`.
  - The reference's synaptic filter and active dendrite are tested bit-for-bit against `aarnn::dynamics` at the engine's step.
  - GNAT analysis calls `aarnn_explorer::gnat`.

## The reference model in one paragraph

The soma follows the engine's Izhikevich transition:

- Euler sub-steps;
- `u` updated from the new `v`;
- the adaptive-threshold offset subtracted from the input current;
- absolute refractoriness.

Dendrites are passive RC compartments (capacitance 1, so currents are in Izhikevich units):

- The membrane time constant is a 20 ms literature default.
- Axial coupling comes from the network's `aarnn_distance_attenuation_per_unit`.
- AARNN's forward and back-propagation gains act at the trunk-soma junction.

Each compartment carries the engine's AMPA/NMDA/GABA filter. The NMDA gate is evaluated at the local voltage, and the engine's calcium/plateau active-dendrite kernel is applied per compartment.

Synaptic currents are scaled by the driving force, using AARNN's reversal potentials and normalised to the engine current at rest. This is an AMES extension: without it, current-based input drives passive dendrites to +300 mV.

Delays are axonal plus bouton latency, taken from the engine's transport model.

What is outside phase 1:

- short-term plasticity;
- homeostasis;
- neuromodulator dynamics;
- long-term plasticity;
- gap junctions.

## CLI

```bash
cargo run -p aarnn-ames --bin ames -- device                         # resource model with fact status
cargo run -p aarnn-ames --bin ames -- reference [--network F --neuron ID]
cargo run -p aarnn-ames --bin ames -- evaluate --variant b --heldout [--ideal] [--disable offsets,noise]
cargo run -p aarnn-ames --bin ames -- gnat
cargo run -p aarnn-ames --bin ames -- optimise --checkpoint-dir D --population 32 --generations 20
cargo run -p aarnn-ames --bin ames -- compile --variant b --backend an231e04 --out D
cargo run -p aarnn-ames --bin ames -- experiment first --budget full --out D --registry R
cargo run -p aarnn-ames --bin ames -- registry --root R list|verify|show ID|rebuild-index
cargo run -p aarnn-ames --bin ames -- --device pika-measured kernel synaptic-filter --out D [--tau-ms 5,300,10]
cargo run -p aarnn-ames --bin ames -- --device pika-measured kernel active-dendrite --out D [--tau-ms 400,1200] [--ca-range training|input|both]
cargo run -p aarnn-ames --bin ames -- --device pika-measured kernel adaptive-threshold --out D [--tau-ms 1000,3500]
cargo run -p aarnn-ames --bin ames -- --device pika-measured kernel nmda-gate --out D [--sensitivity 0.04] [--tau-ms 100]
cargo run -p aarnn-ames --bin ames -- --device pika-measured kernel stp --out D [--tau-ms 200,3500] [--u 0.2]
cargo run -p aarnn-ames --bin ames -- --device pika-measured kernel soma --out D [--preset RS|FS|IB]
cargo run -p aarnn-ames --bin ames -- --device pika-measured experiment time-multiplex --out D [--kernel soma] [--from-report D/report.json]
cargo run -p aarnn-ames --bin ames -- --device rasp-subthreshold experiment subthreshold --out D [--kernels stp,soma] [--temp-delta-k 10]
cargo run -p aarnn-ames --bin ames -- --device pika-measured experiment whole-brain --out D [--pinned]
```

Heavy runs belong in a memory-capped scope, for example `systemd-run --user --scope -p MemoryMax=12G ames experiment first ...`. Rerun the same command to resume a cancelled search.

## Module map

| Spec module | File | Phase 1 |
|---|---|---|
| biological-reference | `src/biological_reference.rs` | working |
| morphology-extractor | `src/morphology_extractor.rs` | procedural layout; SWC and arbor import scaffolded |
| electrophysiology-model | `src/electrophysiology_model.rs` | working |
| circuit-ir | `src/circuit_ir.rs` | working |
| fpaa-resource-model | `src/fpaa_resource_model.rs` | AN231E04 working; trait for others |
| circuit-generator | `src/circuit_generator.rs` | working |
| circuit-simulator | `src/circuit_simulator.rs` | working |
| hardware-compiler | `src/hardware_compiler.rs` | simulated backend complete; AN231E04 manifests + vendor-tool steps |
| fpaa-calibration | `src/fpaa_calibration.rs` | simulated; hardware scaffolded |
| hardware-in-loop | `src/hardware_in_loop.rs` | simulated; Pi.Ka scaffolded |
| optimisation-engine | `src/optimisation_engine.rs` | working (surrogate hook empty) |
| gnat-analysis | `src/gnat_analysis.rs` | working (compartment level) |
| fidelity-evaluator | `src/fidelity_evaluator.rs` | working |
| resource-estimator | `src/resource_estimator.rs` | working |
| distributed-scheduler | `src/distributed_scheduler.rs` | local working; Slurm scaffolded |
| phenotype-registry | `src/phenotype_registry.rs` | working |
| first experiment | `src/experiment.rs`, `tests/first_experiment.rs` | working |
| synaptic-filter kernel | `src/kernel_synaptic_filter.rs` | working (simulated) |
| active-dendrite kernel | `src/kernel_active_dendrite.rs` | working (simulated) |
| adaptive-threshold kernel | `src/kernel_adaptive_threshold.rs` | working (simulated) |
| NMDA voltage-gate kernel | `src/kernel_nmda_gate.rs` | working (simulated) |
| short-term plasticity kernel | `src/kernel_stp.rs` | working (simulated) |
| soma kernel | `src/kernel_soma.rs` | working (simulated) |
| subthreshold FG FPAA device | `src/fpaa_subthreshold.rs` | RASP 3.0 class model with cited facts (many assumed) |
| subthreshold primitives and simulator | `src/circuit_ir.rs` (`SubthresholdPrimitive`), `src/subthreshold_simulator.rs` | working (simulated) |
| subthreshold kernel harness | `src/kernel_subthreshold.rs`, `src/kernel_subthreshold_soma.rs` | working (simulated) |
| whole-brain study (fused neuron chain) | `src/whole_brain.rs` | working (simulated) |
