# Kokkos as an additional scaling path for AARNN (and the SpiNNaker2 question)

Status: research and design only (15 December 2026). Nothing is implemented,
nothing was compiled, and no hardware was touched. The phased plan in
section 12 starts with a proof of concept (P0) that needs the owner's go-ahead.

Owner request:

> "where relevant and appropriate across the neuralmimicry infrastructure
> ensure Kokkos (https://kokkos.org) is implemented/supported. The reason is
> that SpiNNaker2 is now supported by Kokkos and it could well be an
> opportunity to have multiple ways to scale AARNN."

## Summary

- **Kokkos today.** Kokkos 5.3.1 (3 December 2026) is a mature C++20
  performance-portability library from the Linux Foundation's High
  Performance Software Foundation (HPSF). Its licence is Apache-2.0 WITH
  LLVM-exception, which is compatible with AARNN's MIT licence.
  - Backends: Serial, OpenMP, Threads, HPX, CUDA, HIP, SYCL, OpenACC and
    NextSilicon.
  - It runs on every host class we have: aarch64 OpenMP on qc0x, n1sdp and
    dpslot, x86_64 OpenMP on sm00/sm01 and the laptop, and CUDA for the RTX
    3060s (compute capability 8.6).
- **SpiNNaker2 and Kokkos: the claim is weaker than stated.** No Kokkos
  release, branch or backend directory supports SpiNNaker2 as of 15 December
  2026. What exists:
  - Sandia National Laboratories, which runs a 1,152-chip SpiNNaker2 system,
    presented "ongoing work toward a Kokkos backend targeting
    neuromorphic/heterogeneous systems" in March 2026. At that point it had
    early `deep_copy` support and was working toward `parallel_for`.
  - Kokkos core developers listed "Spinnaker" among future backends to keep
    in mind in a June 2026 design discussion.
  - There is no public code, documentation or licence for it. It is a research
    prototype in progress, not support.
- **Recommendation.** Treat Kokkos as an optional per-node kernel backend
  behind a `kokkos` cargo feature, off by default.
  - It sits beside Rayon (which stays the default and the reference) and the
    existing OpenCL/CUDA paths.
  - It leaves the distributed shards, routed spikes and FPAA paths unchanged.
  - Prove it with one kernel before widening it.
- **SpiNNaker2.** Do not route AARNN to SpiNNaker2 through Kokkos. Kokkos has
  no model of event routing, which is what SpiNNaker2 is built for.
  - If AARNN goes to SpiNNaker2, use the native toolchain (bare-metal C on the
    processing elements (PEs), with py-spinnaker2 custom neuron models),
    attached at the shard seam as a "worker".
  - Share the kernel bodies with the Kokkos path through one header-only C++
    kernel core.
  - At full f64 biology, an estimated 10–30 AARNN neurons fit per PE at real
    time (about 1.5–4.5 k per chip), against about 150 k simplified LIF
    neurons per chip in the vendor's figures.
- **P0.** Port `izh_transition`, the Izhikevich/AARNN soma transition. It is
  the one hot kernel that is pure, has no transcendental functions, and can be
  bit-exact on OpenMP, on CUDA and on a Cortex-M4F. That makes it a candidate
  "certified deterministic kernel" in the sense of specification section 8.3.
  - P0 is meant to retire the integration risks (build, FFI, layout, thread
    pools, non-blocking, determinism). It is not expected to show a large
    speed-up, because the step is dominated elsewhere (section 4.3).
- **Elsewhere in the estate,** Kokkos is not appropriate: Gail, nmstt, Tracey,
  Conductor, NMC, Refiner, Customers, Billing, nmchain, AMES circuit search and
  the Webots physics work. Reasons are in section 9.

## 1. Constraints this design must respect

- **Biomimicry first** (owner, 9 December). No kernel is simplified or
  downgraded in precision to gain speed. Every backend runs the full kernels.
  It matches the Rust reference bit for bit where feasible, and otherwise
  within a stated tolerance, with tests.
- **Growth is always on** (owner, 11 December). A backend that cannot follow
  topology changes on every step is not a backend.
- **Non-blocking networks** (owner, 7 and 15 December). Loading or running
  one network must never block another, including inside one process.
- **Rust is authoritative.** `AGENTS.md` and the specification make the Rust
  implementation the single authoritative engine. Specification section 8.3
  defines two numerical profiles:
  - `DeterministicReference`: exact digests, deterministic CPU kernels, and
    only certified GPU kernels;
  - `FastBiological`: a declared tolerance, with no claim of bitwise
    equality.

  Section 8.5 is NON-NEGOTIABLE: no bitwise reproducibility may be claimed
  while state depends on platform f64 transcendentals, unordered reductions or
  uncertified GPU kernels.
- **One concurrency budget.** Specification line 806: async workers, Rayon,
  BLAS and GPU driver threads share one budget rather than each assuming all
  cores. Kokkos' OpenMP pool joins that budget.
- **Prefer Rust** (owner, 25 November). Kokkos is C++, so it is confined to
  one crate and one FFI module (see open question Q2).
- **Self-hosted CI only.** Kokkos tests must not lengthen the X64 Verify job,
  which is already the merge bottleneck at about 85 minutes.
- **Heavy builds.** At most two heavy builds at once (7 December). No builds
  on qc hosts: binaries are copied in.
- **GPUs belong to Gail.** On sm00, sm01 and n1sdp the GPUs serve Gail's LLM
  pool (`gpu_layers: 999` on the sm hosts). The owner's rules "Gail priority"
  and "maximise model size" apply.

## 2. What Kokkos is today

| Item | Fact (Dec 2026) | Source |
|---|---|---|
| Current release | 5.3.1 (3 Dec 2026); 5.3.0 (11 Nov 2026). Semantic versioning since 5.0 | [releases](https://github.com/kokkos/kokkos/releases), [semver post](https://kokkos.org/blog/2025-07-08-aligning-with-semver/) |
| Governance | HPSF Core-stage project since September 2026 | [blog](https://kokkos.org/blog/2026-09-kokkos-graduates-to-hpsf-core/) |
| Backends in `core/src` (develop) | Serial, OpenMP, Threads, HPX, CUDA, HIP, SYCL, OpenACC, NextSilicon (new in 5.3.0). OpenMPTarget was removed in 5.0 | [develop tree](https://github.com/kokkos/kokkos/tree/develop/core/src), [CHANGELOG](https://github.com/kokkos/kokkos/blob/develop/CHANGELOG.md) |
| Language | C++20 required since 5.0.0 (C++20 modules supported) | CHANGELOG 5.0.0 |
| Build | CMake ≥ 3.22; ≥ 3.25.2 for CUDA with C++20 (5.0.0 changelog; the wiki's "3.16" is stale) | CHANGELOG 5.0.0 |
| Compilers (5.x) | GCC ≥ 10.4, Clang ≥ 14, NVCC ≥ 12.2, NVC++ ≥ 22.3, ROCm ≥ 6.2, ARM/Clang ≥ 20.1 | [requirements](https://kokkos.org/kokkos-core-wiki/get-started/requirements.html) |
| Licence | Apache-2.0 WITH LLVM-exception (Core, Kernels, Tools) | [LICENSE](https://github.com/kokkos/kokkos/blob/develop/LICENSE) |
| Arm | `Kokkos_ARCH_ARMV80/81/84/84_SVE`, `A64FX`, `ARMV9_GRACE`, `ARMV9_VERA`, `NATIVE`. aarch64 OpenMP is the generic GCC/libgomp path | [kokkos_arch.cmake](https://github.com/kokkos/kokkos/blob/develop/cmake/kokkos_arch.cmake) |
| NVIDIA | Pascal through Blackwell and Rubin (`AMPERE86` covers the RTX 3060) | same |
| Kokkos Kernels | Dense and sparse BLAS (CrsMatrix SpMV/SpGEMM), batched and graph kernels; versioned with Core (5.3.1, 7 Dec 2026) | [kokkos-kernels](https://github.com/kokkos/kokkos-kernels) |
| Kokkos Tools | Profiling and tuning hooks loaded at run time through `KOKKOS_TOOLS_LIBS` (space-time stack, memory high-water, NVTX/nsys, VTune and Caliper connectors) | [kokkos-tools](https://github.com/kokkos/kokkos-tools) |
| Concurrency | Execution-space instances; `Kokkos::Experimental::partition_space` splits an instance's resources (experimental) | [partition_space](https://kokkos.org/kokkos-core-wiki/API/core/spaces/partition_space.html) |
| Distribution | Ubuntu `libkokkos-dev`: 3.7.01 on 24.04 (too old), 5.0.2 on 26.04, 5.2.2 in the next series; Spack; vendored CMake | [packages.ubuntu.com](https://packages.ubuntu.com/search?keywords=kokkos&searchon=names&suite=all&section=all) |
| Rust | No Kokkos crate on crates.io. Two related projects, both experimental (section 5.1) | crates.io search, 15 Dec 2026 |

Kokkos is a single-source C++ model. Kernels are functors or lambdas
dispatched with `parallel_for`, `parallel_reduce` or `parallel_scan` over
range, multi-dimensional range or hierarchical team policies. Data lives in
`View`s with a layout and a memory space. One build enables one device
backend plus one host-parallel backend, chosen at configure time.

## 3. SpiNNaker2 and Kokkos: what is actually true

### 3.1 The claim

The claim is that "SpiNNaker2 is now supported by Kokkos". **Verdict: not
supported, as of 15 December 2026.** There is a credible research effort that
may lead there.

Evidence:

1. **No backend in Kokkos.**
   - Backend directories on `develop`: Cuda, HIP, HPX, NextSilicon, OpenACC,
     OpenMP, SYCL, Serial, Threads.
   - The CHANGELOG for 4.7 through 5.3.1 does not mention SpiNNaker or
     neuromorphic hardware.
   - No branch, issue or pull request in the kokkos organisation is about a
     SpiNNaker backend. A code search of the organisation for "spinnaker"
     returns 0 results.
2. **Sandia's work in progress.**
   - Bradley Theilman (Sandia) gave "Neuromorphic Integration into the Kokkos
     Ecosystem" at the Kokkos User Group meeting on 20 March 2026
     ([programme](https://kokkos.org/blog/kug-2026-program-announced/),
     [video](https://youtu.be/YESNZBW57SA)).
   - The [field report](https://kokkos.org/blog/2026-03-kug-report/)
     describes it as "ongoing work toward a Kokkos backend targeting
     neuromorphic/heterogeneous systems", with early `deep_copy` support and
     work toward `parallel_for`.
   - The report does not name SpiNNaker2. The inference that SpiNNaker2 is the
     target rests on two facts:
     - Sandia operates NERL Braunfels, a SpiNNaker2 system of 24 boards × 48
       chips with 175 M neurons, delivered early 2025
       ([Sandia](https://www.sandia.gov/news/publications/hpc-annual-reports/article/advancing-neuromorphic-computing-at-the-neural-exploration-and-research-lab/)).
       Sandia's early work on it "has focused on numerical simulation codes".
     - A Sandia author co-authors py-spinnaker2.
3. **Kokkos developers anticipate it.** In the Kokkos "Memory Space Instances"
   design issue, a 16 June 2026 comment from a core developer asks "Are there
   issues around NextSilicon/Cerebras/Spinnaker?" and answers "Don't think
   so" ([kokkos#9195](https://github.com/kokkos/kokkos/issues/9195)).
4. **The vendor says nothing about Kokkos.** SpiNNcloud renamed itself
   Sparxity in October 2026. It installed JUBIS at the Jülich Supercomputing
   Centre (656,640 cores, about 4,320 chips) and ships its own sparse-kernel
   software ("sparta") to SpiNNaker2 customers. Its announcements do not
   mention Kokkos
   ([report](https://www.supercomputing.news/emerging/sparxity-spinncloud-julich-jubis-spinnaker2),
   [DCD](https://www.datacenterdynamics.com/en/news/spinncloud-rebrands-to-sparxity-announces-cluster-deployment-at-j%C3%BClich-center-in-germany/)).

So the accurate statement is: *Sandia is building an experimental Kokkos
backend for neuromorphic and heterogeneous hardware, very probably for its
SpiNNaker2 system. It is not released, documented or licensed publicly, and
its execution model is unknown.* If the owner has a newer source (a talk,
paper or announcement after March 2026), it should be added here (Q1).

### 3.2 SpiNNaker2 in brief

| Item | Value | Source |
|---|---|---|
| PE | ARM Cortex-M4F with a single-precision FPU only (no f64 hardware); 150 MHz at 0.5 V or 300 MHz at 0.8 V, DVFS per PE | [chip paper, Jul 2026](https://arxiv.org/abs/2607.24396) |
| PE SRAM | 128 kB per PE (code, data and stack); quad-shared in synchronous mode; reachable over the network-on-chip (NoC) | same |
| PE accelerators | exp/log (s16.15, s0.31, f32; 7–22 cycles); 16×4 int8/int16 MAC array; KISS64 PRNG per PE; one true random number generator (TRNG) per chip | same |
| Chip | 152 PEs (38 quads), GF 22FDX, 102 mm²; 2 LPDDR4 interfaces (up to 4 GB each, 25.6 Gbit/s raw each) | same |
| DRAM fitted | 2 GB per chip; 48 chips per board (about 96 GB per board) | [system paper, 2024](https://arxiv.org/abs/2401.04491) |
| Event routing | Router with 16 K entries; multicast packets with a 32-bit source key and up to 128-bit payload; 6 chip-to-chip links; 1 GbE UDP host link | chip paper |
| Vendor SNN figures | > 150 k LIF neurons and > 1.8 G synaptic events/s per chip at a 1 ms step; 16-bit synapses in SRAM; f32 neuron updates | chip paper |
| Systems | TU Dresden: about 5 M cores, 35 k chips, 8 racks. Sandia Braunfels: 1,152 chips. JSC JUBIS: about 4,320 chips | [TU Dresden](https://tu-dresden.de/ing/elektrotechnik/iee/hpsn/spinnaker2/at-a-glance), Sandia, JSC report above |
| Software | Bare-metal C on PEs (GCC); host C++ UDP library; py-spinnaker2 (Apache-2.0, 0.8.0 on Zenodo August 2026, docs at 0.9.0), with LIF, Izhikevich and custom neuron models; sPyNNaker not yet ported | chip paper, [py-spinnaker2 docs](https://spinnaker2.gitlab.io/py-spinnaker2/index.html), [Zenodo](https://zenodo.org/records/21776585) |
| Without hardware | py-spinnaker2's Brian2 backend runs its built-in models with the hardware's weight and delay quantisation. It does **not** emulate a PE, so it cannot run custom PE code. No public PE emulator was found | py-spinnaker2 docs |
| Access | JSC JUBIS through JSC's regular allocation process. TU Dresden offered remote single-chip boards and project-based access (mailing list, about 2023). Purchase from Sparxity. Braunfels is an NNSA system | JSC report, [spinnakerusers](https://groups.google.com/g/spinnakerusers/c/FrU4ybq0LDg) |

## 4. AARNN today: where a Kokkos backend would attach

### 4.1 Execution paths that exist (origin/main, 19c3c3a6)

| Path | Where | Notes |
|---|---|---|
| Serial CPU reference | `src/neuron_kernels.rs`, `src/aarnn/*.rs` | Pure functions (`lif_transition`, `izh_transition`, `graded_transition`, `apply_synaptic_filter`, `stp_step`, ...). The module says device kernels are not routed through it "until their equivalence gate is complete". |
| Rayon CPU | `src/runner.rs` (`parallel` feature) | Parallel over post-synaptic rows (`into_par_iter`), gated by `can_parallel_light` and `NM_SIM_PAR_*`. |
| OpenCL and CUDA | `src/cl_compute.rs`, `src/gpu_api.rs` (`opencl`, `cuda`) | Two hand-maintained device sources mirror the Rust kernels: `PROGRAM_SOURCE` (OpenCL C) and `CUDA_PROGRAM_SOURCE` (NVRTC, `compute_75`, default `--fmad`). Covers LIF, Izhikevich, AARNN, `syn_acc_*` (dense, sparse, delay, release, STP), `syn_filter`, `stp_update`. A runtime gate (`verify_reference_equivalence`) checks fixed vectors at start-up with 1e-12 to 1e-10 absolute tolerance. Buffers are written and read every step. |
| WGSL | Not in aarnn_rust (wgpu is only the egui renderer) | The "WGSL scaffold" is the legacy monorepo crate `aarnn/` (`update_energies_gpu`, wgpu 0.20). WGSL has no f64, so it cannot run AARNN's f64 kernels at full precision. |
| Sparse backend | `crates/aarnn-explorer` | Runs a non-AARNN neuron; open decision D-SW-003. Whole-CNS fly and vision wait on "the sparse backend with AARNN dynamics" (biomimetic-drosophila D35, D37). |
| Stable shard executor | `src/shard_executor.rs`, `src/partial_shard_executor.rs` | Deterministic reference fabric; no AARNN biology yet (rpi5 plan, item 7). |
| Distributed layer shards | `src/distributed.rs`, `src/layer_shard.rs` | Whole-layer shards across nodes, spike batches, routed delivery (M5, `NM_SPIKE_ROUTING`). |
| FPAA / analogue | `crates/aarnn-ames`, `crates/aarnn-fpaa-orchestrator`, `src/fpaa_link.rs` | Kernel-level analogue circuits verified against the engine's Rust functions. |

### 4.2 Data layout: AoS or columnar?

Mostly columnar per layer, with three exceptions that matter for any device
backend.

- **Columnar (structure of arrays), contiguous `ndarray`.** Per layer:
  - `v_h`, `u_h`, `thr_offset_h`, `izh_refr_h`;
  - `syn_ampa_h`, `syn_nmda_h`, `syn_gaba_h`;
  - `dend_ca_h`, `dend_plateau_h`, `rate_ema_h`, `x_pre_h`, `x_post_h`;
  - `stp_u_h`, `stp_x_h`, `last_spk_h`, `rate_h`.

  Each is a `Vec<Array1<_>>` (one contiguous array per layer). Per-synapse
  `syn_ax_len`, `syn_den_len` and `syn_myelin` are flat `Vec<f32>`. These
  wrap directly as unmanaged 1-D Kokkos Views with no copy.
- **Dense row-major weights.**
  - The matrices are `w_in`, `w_hh_fwd`, `w_hh_bwd`, `w_hh_rec`, `w_gap` and
    `w_out`, each an `Array2<f64>` of (post × pre). They wrap as 2-D
    `LayoutRight` Views.
  - They are also the scaling problem: 8 B × H² per matrix, about
    34 B per hidden² entry with counters, and 1.3–1.6 ns per hidden² entry
    per step (D35).
  - M2 "compact state" in `docs/execplans/rpi5-cluster-viability.md` replaces
    low-density blocks with sparse storage.
- **AoS exception 1: per-neuron parameters.**
  - `bio_h: Vec<Vec<AarnnBioParams>>` is about 55 fields per neuron and
    includes a `String` (`izh_preset`).
  - `update_izh_layer_cpu` calls `IzhikevichParams::from_preset(&preset, dt)`
    per neuron per step. That calls `to_uppercase()`, so it allocates a
    `String` per neuron per step in the hot loop.
  - Any device path needs a flattened SoA parameter cache, rebuilt when growth
    adds or removes neurons.
  - Moving the Rust path to the same cache is bit-identical and should be
    measured as its own benchmark arm, so that Kokkos is not credited with it.
- **AoS exception 2: jagged connectivity.** `recv_in/fwd/bwd/rec/out` are
  `Vec<Vec<Vec<(usize, usize)>>>` (pre index, synapse index per post
  neuron). A device path needs CSR (row pointers, column indices, synapse
  ids), as `CLSparseBuffers` already builds for OpenCL.
- **AoS exception 3: spike history.** `spk_hist_h` is a
  `VecDeque<Array1<i8>>` per layer, which is not contiguous. Delayed reads
  need a ring buffer laid out as one (hist_len × n) array with a head index.

### 4.3 Where step time goes

- The dense matrices dominate: per-step O(H²) bookkeeping and accumulation.
  - About 1.3–1.6 ns per hidden² entry per step: 135–148 ms per step for the
    12 k fly networks on the laptop.
  - Strided weight gathers in `Runner::step/i_h0/accum`.
  - `connection_presence_rows` scans, about 1 ms on qc02.
- The memory audit found the host memory-bandwidth bound with many idle cores
  (performance notes, 29 April).
- Per-neuron transitions such as `izh_transition` are O(H). They are a small
  share of the step today.
- The largest scaling levers are therefore algorithmic, and are already
  planned:
  - M1: copy discipline;
  - M2: compact state;
  - M4: sub-layer shards;
  - M5: routed spikes;
  - D-SW-003: AARNN dynamics on a sparse backend.

  A new parallel backend does not change O(H²) work into O(nnz) work.

### 4.4 Determinism status relevant to a second implementation

- Stochastic release is already counter-based: `release_draw(synapse,
  time_step)` is a 64-bit multiply hash. It ports bit-exactly to C++, CUDA and
  a Cortex-M4.
- Rayon paths are post-centric gathers with per-row serial sums, and there
  are no float atomics. A Kokkos `parallel_for` over rows with the same inner
  order reproduces them bit for bit.
- Transcendentals appear in the per-neuron hot path:
  - `MgBlock::unblocked_fraction` calls `exp` per neuron per step;
  - `apply_active_dendritic_compartment` computes two `exp(-dt/tau)` per call.

  Decays in `precalculate_decays` are exps of constants. Rust's `f64::exp`
  and C++ `std::exp` both call glibc on our Linux hosts, so they agree on one
  host. CUDA's `exp` does not. Under specification 8.5 these kernels are
  `FastBiological` unless a project-owned deterministic `exp` is adopted
  (Q3).

## 5. Rust interoperability

### 5.1 Options

| Option | Maturity | Verdict |
|---|---|---|
| `extern "C"` facade (C++ shim with non-template functions over pointer + length) + `cmake` crate in `build.rs` | Standard. The repository already builds vendored C code with the `cmake` crate (`third_party/ibverbs-sys`) and uses `bindgen` (`third_party/mpi-sys`) | **Recommended.** Few functions, plain-old-data arguments, `unsafe` confined to one module with a safe wrapper. |
| `cxx` bridge | Mature crate | Adds value for rich C++ types. Ours are slices and scalars. Optional later. |
| `bindgen` over a C header | Mature | Unnecessary for about 10 hand-written signatures; a C header is still published for the SpiNNaker2 kernel core (section 8.5). |
| Krokkos (CEA and Télécom Paris; extends `cxx`, wraps Views behind `Deref`/`Index`) | Experimental. Talk at the HPSF Community Summit, February 2026; Zenodo record CC BY 4.0; no public repository found | Watch, do not depend. |
| `poc-kokkos-rs` (pure-Rust "Kokkos-like" API over Rayon) | Proof of concept, 4 stars, no licence | Not Kokkos; no value over Rayon. |

### 5.2 Build plumbing

- **New crate** `crates/aarnn-kokkos-sys`, MIT for our code and
  `Apache-2.0 WITH LLVM-exception` for vendored Kokkos.
  `aarnn_rust` gains a feature `kokkos = ["dep:aarnn-kokkos-sys"]`, which is
  off by default and not in `engine_runtime` until P3.
- **`build.rs` modes:**
  1. `KOKKOS_ROOT` or `Kokkos_DIR` is set: use an installed Kokkos. This
     covers developers on Ubuntu 26.04 (`libkokkos-dev` 5.0.2) or Spack.
  2. Otherwise build a vendored Kokkos release tarball, pinned by SHA-256
     (Kokkos publishes SHA-256, signatures and SLSA provenance). Install it
     into `OUT_DIR` with:

     ```text
     -DKokkos_ENABLE_SERIAL=ON -DKokkos_ENABLE_OPENMP=ON
     -DBUILD_SHARED_LIBS=OFF -DCMAKE_POSITION_INDEPENDENT_CODE=ON
     -DCMAKE_CXX_STANDARD=20 -DCMAKE_BUILD_TYPE=Release
     -DCMAKE_CXX_FLAGS="-ffp-contract=off -fno-fast-math"
     ```

     Position-independent code is needed because `aarnn_rust` also builds a
     `cdylib`. Use a generic architecture (`ARMV80` on arm64, no `NATIVE`)
     so one package serves Falkor, Neoverse N1 and Cortex-A76.
- **The shim** (`csrc/*.cpp`) is a CMake target linking `Kokkos::kokkos`.
  `build.rs` emits:
  - `rustc-link-lib=static=kokkoscore` (plus `kokkossimd` if used);
  - `gomp`, `stdc++` and `dl`.
- **Cost.** A clean vendored Kokkos Core build takes a few minutes and 1–2 GB
  of RAM per job (ESTIMATE; to be measured in P0). It is cached per target
  directory. Never share `CARGO_TARGET_DIR` across worktrees (existing rule).
- **CI.** A separate job triggered by a `kokkos` label, on the self-hosted X64
  and ARM64 runners, so the X64 Verify job does not grow.
- **OpenMP runtime clash.** If another linked dependency brings LLVM `libomp`
  (OpenCV and MuJoCo builds can), mixing it with `libgomp` breaks. P0 checks
  `ldd` on the release binary.

### 5.3 Moving data without per-step copies

- **Host backends (Serial, OpenMP).**
  - Views are unmanaged
    (`View<double*, HostSpace, MemoryTraits<Unmanaged>>`), built on each call
    over the Rust buffers.
  - This is zero-copy and costs nothing per step. Rust keeps ownership and
    lifetime.
  - The shim keeps no pointer after it returns.
- **Layout adapters,** owned by the Rust side and stamped with a topology
  generation:

  | Adapter | Content |
  |---|---|
  | `ParamCache` | SoA per-neuron parameters: Izhikevich a, b, c, d, v_th; threshold increment, minimum and maximum; decays; NMDA ratio; gains |
  | `CsrCache` | receive lists as CSR |
  | `SpikeRing` | the (hist_len × n) spike history |

  Growth, pruning or a parameter change bumps the generation, and the next
  call rebuilds only the dirty layer, as the `cl_w_*_dirty` flags do today.
  The adapters are plain Rust and benefit the Rayon path too.
- **Device backends (CUDA, P1b only).**
  - State must stay resident on the device between steps, with only spikes
    and outputs crossing per step and dirty rows uploaded after growth.
    Otherwise the PCIe copies of the current OpenCL pattern (write and read
    every step) eat the gain.
  - Residency conflicts with the Runner owning state in host `ndarray`s
    while growth, morphology and plasticity commits run on the CPU.
  - That conflict is the main engineering cost of any GPU path, whether
    Kokkos or OpenCL.

### 5.4 Numerics

- **No contraction, no fast-math.** Rust never fuses a × b + c. GCC fuses by
  default in GNU mode on aarch64 (and on x86 with FMA enabled). The shim and
  Kokkos are compiled with `-ffp-contract=off`. CUDA uses `--fmad=false` for
  kernels certified as deterministic.
- **Exact operation semantics.** `f64::clamp` is two explicit comparisons
  (match in C++). `f64::max`/`min` lower to `maxnum`/`minnum`, which differ
  from `std::max` for NaN and may differ for ±0. P1 kernels that use them pin
  the semantics in the kernel core, with tests over NaN, ±0 and ±inf.
- **Reductions.** No `parallel_reduce` over f64 in committed state paths. Use
  per-row serial sums or a fixed segmented tree mirrored in Rust
  (specification 9.4). No float atomics.
- **Transcendentals.** `exp`, `ln` and `powf` follow Q3: either a
  project-owned correctly rounded implementation used by Rust and every
  backend, or `FastBiological` with a stated tolerance.

### 5.5 Threads and the non-blocking rule

- **One budget.** `NM_KOKKOS_THREADS` (and `OMP_NUM_THREADS`) is derived from
  the same budget as `RAYON_NUM_THREADS` and `NM_SIM_PAR_MAX_WORKERS`.
  Pinning has one owner: either `core_affinity` or `OMP_PROC_BIND`/
  `OMP_PLACES`, never both.
- **No nesting.** Kokkos is called only from a network's step control thread,
  never from inside a Rayon task, a tokio worker's async context, or another
  Kokkos kernel.
- **Never block another network.**
  - Kokkos' OpenMP default instance is process-wide. Two networks stepping in
    one process would contend at dispatch and for the same pool.
  - P0 uses a try-lock: if the instance is busy, that network's step uses the
    Rust path.
  - Because P0's kernel is bit-exact, switching backend per step cannot
    change results. Only bit-exact kernels may use this fallback.
  - P1 evaluates per-network instances from `partition_space`, which is
    experimental and whose concurrent-dispatch guarantees must be tested.
- **Start-up.** `Kokkos::initialize` runs once per process (`OnceLock`), and
  `finalize` runs from an exit hook before static destructors.
  `initialize` must not run on a path that holds a network lock.

## 6. Mapping AARNN kernels onto Kokkos

| Kernel (Rust) | Kokkos pattern | Difficulty | Determinism class | Notes |
|---|---|---|---|---|
| `izh_transition`, `lif_transition` (`neuron_kernels.rs`) | `parallel_for` over neurons (RangePolicy) | Low | Bit-exact on CPU, CUDA (no fmad) and M4F soft-float | P0. Sub-steps (≤ 64) are a per-neuron loop with early exit; masked SIMD is possible later. |
| `graded_transition`, `graded_release` | `parallel_for` | Low | Transcendental (logistic) | With P1 neurons. |
| `apply_synaptic_filter` (AMPA/NMDA/GABA, Mg block) | `parallel_for`, fused with the neuron update | Low | `exp` per neuron (Mg block) | Decays from `precalculate_decays` passed in as parameters. |
| `apply_active_dendritic_compartment` | `parallel_for` | Low | `exp(-dt/tau)` per call | Hoisting the invariant exps is bit-identical (same inputs, same function) and helps Rust too. |
| Synaptic accumulation (`i_h0/accum`, fwd/bwd/rec/out; delays, attenuation, STP scale, stochastic release) | `parallel_for` over post rows; serial inner loop over CSR in Rust's order. A TeamPolicy (team per row, vector over synapses) only in `FastBiological` | Medium–high | Bit-exact if the inner order is preserved | The real hot loop. Port after M2 compact state and D-SW-003 settle the layout; porting the dense O(H²) loop optimises the wrong algorithm. |
| `ReleasedEvent` recording (morphology events) | Flag array, then `parallel_scan` for offsets, then fill | Medium | Deterministic order (post, list order) | Replaces per-thread `Vec` pushes. |
| `stp_step` / `stp_update_slice` | `parallel_for` over presynaptic cells | Low | Exact (mul/add) | |
| STDP / triplet proposals, `commit_weight_proposals` | Proposals with `parallel_for` into an exclusive buffer; commit stays in Rust | Medium | Exact if the commit order is canonical | Specification 9.4: "private command buffer". |
| `homeostatic_scale_rows`, `apply_synaptic_scaling_matrix_rows`, `enforce_dale_matrix_cols` | Row or column `parallel_for` | Low | Row sums serial per row | Dense today; sparse after M2. |
| `apply_local_gap_junction_coupling` (spatial hash, radius) | Build the cell list (sort by cell), then `parallel_for` over neurons, neighbours in fixed order | Medium | Exact with fixed neighbour order | Grid rebuilt on movement or growth. |
| `compute_delay_and_attenuation` (`transmission.rs`) | `parallel_for` over synapses at topology change | Low | Exact (except jitter hash; check) | Per-synapse precompute, not per step. |
| Neuromodulator globals, brain-wide reductions | Rust (scalar or small) | n/a | | Cheap; keep. |
| Connection presence and weight maintenance scans | Rust, then removed by M2 | n/a | | An algorithmic fix, not parallelism. |
| Growth, pruning, morphology, topology transactions | Rust only | n/a | | Allocation-heavy, branchy, 3D geometry. They own the generation counter that invalidates Kokkos caches. |

The hard parts and how this design handles them:

- **Irregular sparse connectivity.** Post-centric CSR gathers with the
  existing per-row order. On a GPU, load imbalance from hub neurons calls for
  TeamPolicy, which changes the order and therefore moves the kernel to the
  `FastBiological` profile.
- **Spike queues and delays.** A ring buffer of past spike frames plus
  per-synapse delay steps, as today's `hist_s_at`/`hist_h_at`. No event queue
  is needed on node-local kernels.
- **Growth changing topology.** Kokkos holds no topology between calls
  beyond generation-stamped caches that Rust invalidates. A growth event
  costs one CSR or parameter rebuild for the affected layer.

## 7. Coexistence with Rayon, GPU, FPAA and distributed shards

```
cluster level   orchestrator, placement, layer/sub-layer shards, routed spikes,
                central backup                         (unchanged; no Kokkos)
                  |                                   |
node level      one shard's Runner step             SpiNNaker2 board as a
  kernel seam:  Rust reference | Rayon | Kokkos     "worker" at the shard seam
                (OpenMP / CUDA) | OpenCL/CUDA-NVRTC  (native PE code, AER/UDP)
                  |
hardware        FPAA kernels through AMES and the orchestrator (unchanged)
```

- **Kokkos complements Rayon; it does not replace it.** Rust and Rayon stay
  the default and the authoritative reference. Kokkos is one more
  implementation selected at run time per kernel. It uses a selector such as
  `NM_COMPUTE_BACKEND=kokkos`, beside the existing `compute.backend`
  transitions, and falls back to the CPU reference on any gate failure.
- **Kokkos versus the existing GPU code.** AARNN maintains three
  implementations of each device kernel: Rust, OpenCL C and CUDA C. If Kokkos
  CUDA proves equal or better (P1b), the two device sources could become one,
  so that only Rust and Kokkos C++ remain. That consolidation is a benefit to
  measure, not assume. OpenCL also covers non-NVIDIA devices that Kokkos HIP
  and SYCL would need separate builds for.
- **Kokkos is per node and does not scale the cluster.** Kokkos Remote Spaces
  and kokkos-comm would duplicate the existing gRPC/AER data plane and are
  not proposed.
- **FPAA is unchanged.** AMES verifies circuits against the engine's Rust
  functions, which remain the reference.
- **SpiNNaker2 enters at the shard seam, not the kernel seam.** Per-kernel
  offload over a 1 GbE UDP link would cost milliseconds per call against a
  1 ms biological step. A board must own whole layers or shards and run the
  entire step loop on chip. It exchanges spike batches with the cluster
  through the M5 routed-spike boundary, as any worker does.

## 8. The SpiNNaker2 path for AARNN

### 8.1 What one neuron costs (ESTIMATES, to be measured in P2a)

**Resident state per neuron** in SoA f64, kernel fields only:

- dynamic state: about 128 B (v, u, threshold, three receptors, dendrite Ca
  and plateau, rate EMA, traces, STP u and x, refractory, rates);
- parameters: about 360 B (Izhikevich, threshold, decays, Mg block,
  dendrite, graded, STP, plasticity, neuromodulator sensitivities);
- spike ring: hist_len bytes;
- delayed input ring: 3 receptors × max delay × 8 B.

That is about 0.5–1 KB per neuron, against the rpi5 plan's 3.4 KB per neuron
for all biology state on the host, morphology included.

**Synapses** live in DRAM rows fetched by DMA on spike arrival, as sPyNNaker
does. Each costs about 16–28 B (f64 weight, pre id, birth step, delay steps,
attenuation).

**Compute per neuron per 1 ms step.** The M4F has no f64 hardware, so f64
runs in software.

| Item | Count (shared-brain profile) | Cycle cost | Subtotal |
|---|---|---|---|
| Soma, filter, dendrite, threshold and traces | about 100 f64 operations | about 50–100 cycles each (libgcc soft-float) | 5–10 k cycles |
| Mg block | 1 f64 `exp` in software | about 2–4 k cycles | 2–4 k cycles |
| Synaptic events | 2,260 synapses × 5 Hz × 1 ms ≈ 11 events | about 300–400 cycles each (f64 multiply-add, release hash, DMA share) | about 4 k cycles |
| STDP on post spikes | amortised | | 4–9 k cycles |

The mean rate of 5 Hz is an ASSUMPTION. The total is about 15–25 k cycles per
neuron per step at that rate. Allowing for lower rates and less STDP, the
range is about 10–30 k cycles, which gives the 10–30 neurons per PE in 8.2.

### 8.2 Fit at full f64 biology (real time, 1 ms step)

| Unit | AARNN neurons (ESTIMATE) | Vendor LIF figure | Bound by |
|---|---|---|---|
| PE at 300 MHz (300 k cycles/step) | 10–30 | about 1,000 (1,024 per core in the benchmark) | soft-float f64 compute |
| PE by SRAM (~60 KB data after code, stack and DMA buffers) | about 60–120 | | memory (binds below real time) |
| Chip (152 PEs, 2 GB DRAM) | 1.5–4.5 k | > 150 k | compute |
| 48-chip board | 70–220 k | about 7 M | compute |
| Braunfels-size system (1,152 chips) | 1.7–5 M | 175 M (Sandia) | compute |
| JUBIS-size system (about 4,320 chips) | 6–20 M | | compute |
| TU Dresden system (about 35 k chips) | 50–160 M | | compute |

Checks:

- **DRAM bandwidth.** 4.5 k neurons × 11 events × 24 B is about 1.2 GB/s at
  real time, roughly double with STDP write-back, against 6.4 GB/s raw per
  chip. That fits.
- **Router.** Keys per source PE, not per neuron, keep the 16 K entries
  sufficient. Growth changes which PEs a source targets, so routes must
  change online (risk R6).
- **Graded cells.** A graded cell's f64 membrane value (8 B) fits the 128-bit
  multicast payload. That suits AARNN's graded-release boundary.

The f64-on-M4F penalty (roughly 35–100× fewer neurons per chip than the
vendor's f32 LIF) is the price of not simplifying. Two levers trade precision
for density, roughly 5–10× each:

- hardware f32;
- the exp/log accelerator (s16.15 or f32).

Both change numerics, so neither is proposed without the owner (Q6). A run
below real time instead raises neurons per PE until SRAM binds, at about
60–120 (Q7).

### 8.3 What stays off-chip

- **Growth.** Neurogenesis, pruning, morphology and 3D placement, and
  topology transactions. The host plans them; the board receives new synaptic
  rows, router entries and neurons in reserved slots. SpiNNaker's structural
  plasticity precedent covers synaptic rewiring within preallocated rows, not
  new neurons
  ([Bogdan et al. 2018](https://www.frontiersin.org/articles/10.3389/fnins.2018.00434/text)).
  Growth is always on, so this host-to-board reconfiguration loop is
  continuous and its latency is a key risk (R6).
- **Brain-wide state.** Neuromodulator globals and brain-wide reductions are
  reduced on the host or a reduction tree, then broadcast per step.
- **Durability.** Snapshots, central backup, checkpoints and the WAL go
  through host DMA reads.
- **Interfaces.** Sensory and motor I/O (Webots, MuJoCo, NAO), the Gail
  interface and the orchestrator.
- **Dense bookkeeping** such as connection presence counters.

### 8.4 Kokkos route or native route?

- **The Kokkos route** depends on Sandia's unreleased backend.
  - Kokkos expresses bulk data-parallel kernels launched by a host thread. It
    has no concept of multicast events, timer-driven loops or
    packet-triggered handlers, and those are AARNN's spiking communication.
  - At best, Kokkos could run the per-neuron update across PEs while event
    exchange still needs the native router API.
  - If launches are host-driven over Ethernet, a 1 ms step is out of reach.
  - Sandia's stated focus (numerical simulation codes) suggests bulk solvers,
    not spiking networks.
- **The native route** runs the whole step loop on the PEs: timer tick,
  packet-received handler and DMA row fetch, as SpiNNaker applications always
  have. py-spinnaker2 (Apache-2.0) supports custom neuron models with C data
  structures.
  - It needs C or C++ code on the PEs. The kernel core is reused: AARNN's
    kernel bodies are written once as header-only, allocation-free C++
    functions on scalars (`AARNN_KERNEL_FN` expands to
    `KOKKOS_INLINE_FUNCTION`, to `__host__ __device__`, or to
    `static inline` for `arm-none-eabi`). Kokkos functors and a PE
    application then call the same bodies, verified against Rust by the same
    vectors.
- **Verdict.** Native, at the shard seam (section 7). Revisit Kokkos on
  SpiNNaker2 if Sandia publishes a backend that also exposes the event
  fabric, or if a bulk numeric AARNN workload appears that suits it.

### 8.5 Development without hardware

1. Compile the kernel core for Cortex-M4F (`-mcpu=cortex-m4
   -mfpu=fpv4-sp-d16 -mfloat-abi=hard`). Run the P0 equivalence vectors under
   QEMU (`mps2-an386`, a Cortex-M4 with FPU). libgcc's soft-float `+ − × ÷`
   are correctly rounded, so the f64 mul/add kernels should match x86 and
   aarch64 bit for bit. This is a test, not an assumption.
2. Measure cycles per neuron on any Cortex-M4F development board running
   from single-cycle SRAM. That replaces the cycle ranges in 8.1 with
   measurements. This requires a board purchase (Q5).
3. The py-spinnaker2 Brian2 backend only checks network semantics for the
   built-in models. It cannot run AARNN's kernels.

## 9. Elsewhere in the estate

| Service | Verdict | Reason |
|---|---|---|
| AARNN (`aarnn_rust`) | **Appropriate, optional, per node** | Data-parallel f64 kernels over SoA state; sections 5–8. |
| AMES / FPAA search (`crates/aarnn-ames`) | Not appropriate | Many small, branchy, independent circuit simulations (Rust `circuit_simulator.rs`) are already embarrassingly parallel across candidates and jobs (Rayon, Slurm). Kokkos would add C++ without a kernel worth porting. Revisit only if a batched ensemble simulation of one large circuit appears. |
| Gail | Not appropriate | LLM routing, orchestration and trading bridge. Heavy numeric work is PyTorch/libtorch (`tch`) and llama.cpp/Ollama backends with their own CUDA paths. |
| nmstt | Not appropriate | Whisper through `whisper-rs` (whisper.cpp/ggml), which has its own CPU, SIMD and CUDA backends. |
| Tracey | Not appropriate | Event-driven telemetry, fuzzy inference and governance; latency-bound, not throughput-bound. |
| Conductor, Refiner, Customers, Billing, nmchain | Not appropriate | Control plane, web, identity, ledger: I/O-bound. |
| NMC (C++) | Not appropriate as a compute user | Kubernetes and fleet operations, no numeric kernels. Optional: expose a node's Kokkos capability (backends, CUDA arch) in inventory, so placement can prefer Kokkos-capable workers, the way specification line 313 asks for accelerator capabilities. |
| Webots physics work (`simulation_environment`, Webots fork) | Not appropriate | ODE-based C/C++ with serial constraint solving. Distributing physics is a domain-decomposition and transport problem (`docs/execplans` distributed Webots work), not a kernel-portability one. GPU physics, if wanted, has dedicated engines; Kokkos would mean rewriting the solver. |
| Legacy `aarnn/` crate (WGSL energies) | Not appropriate | Legacy; f32-only WGSL; superseded by aarnn_rust. |

## 10. Provisioning (swarmhpc)

How AARNN reaches hosts today:

- CI builds per-arch, per-Ubuntu-series `.deb` packages on the self-hosted
  X64 and ARM64 runners (`build-and-release.yml`).
- The `aarnn_native_node` role installs the matching package from the release
  with a SHA-256 check and sets `/etc/default/aarnn-node`
  (`aarnn_native_node_gpu_backend: auto`).
- Containers install the same `.deb`.

Proposal:

- **OpenMP (all hosts): vendored static Kokkos inside the existing `.deb`.**
  - No host provisioning is needed beyond `libgomp1` (a GCC runtime package
    already on Ubuntu; add it to the package `Depends`).
  - Use generic architecture flags: `ARMV80` on arm64 covers Falkor, N1 and
    A76; baseline x86-64 on amd64.
  - Host-tuned variants (`ARMV84`, `NATIVE`) only if P0/P1 measure more than
    10 % gain.
- **CUDA (P1b only, conditional on GPU time; Q4).** A separate package
  variant, `aarnn-rust-cuda`.
  - Kokkos built with `Kokkos_ENABLE_CUDA` and `Kokkos_ARCH_AMPERE86`, with
    static cudart.
  - The sm hosts have CUDA 13.3 at `/usr/local/cuda-13.3`; NVCC must be at
    least 12.2 and CMake at least 3.25.2.
  - n1sdp is arm64 with a 16 GiB GPU of unconfirmed model; it would need its
    own arm64 CUDA variant.
  - The role chooses the variant per host.
- **Spack: not on hosts.** Hosts receive prebuilt packages, and "no builds on
  qc hosts" stands. Spack is reasonable on CI runners only if many Kokkos
  variants are needed. A pinned tarball plus CMake in `build.rs` is simpler.
- **System packages: not at run time.** The fleet mixes Ubuntu 24.04, 25.04
  and 26.04, and 24.04's Kokkos is 3.7. A system Kokkos remains a developer
  convenience through `KOKKOS_ROOT`.
- **Role changes (`aarnn_native_node`):**
  - `aarnn_native_node_compute_backend` (default `rayon`; `kokkos` per host in
    `host_vars`);
  - `aarnn_native_node_kokkos_threads`, and `OMP_PROC_BIND`/`OMP_PLACES`
    (default unset, with `core_affinity` as the single pinning owner);
  - the package variant;
  - all rendered into `aarnn-node.env.j2`.
  - Quiet-restart policy: changes roll one host at a time, failover-gated.
- **Licences.** Add `LICENSES/LLVM-exception.txt` and REUSE annotations for
  the vendored tarball. Record Kokkos in the SBOM and
  `LICENSING-EXCEPTIONS.md` if the project's policy requires it.

## 11. Recommendation

1. **Proceed with P0 only**, a bounded proof of concept. The decision to go
   further rests on its measurements.
2. **Position Kokkos** as an optional per-node kernel backend. Rust and Rayon
   remain the default and the reference. Kokkos never sits in the
   cluster-scaling path, which stays M1–M6 and D-SW-003.
3. **Order the scaling levers by expected gain for AARNN:**
   1. algorithmic and state changes already planned (M1, M2, M4, M5,
      D-SW-003);
   2. node kernels (Rayon tuning, then Kokkos OpenMP);
   3. GPU (Kokkos CUDA or the existing OpenCL/NVRTC, only where GPU time
      exists);
   4. neuromorphic hardware (SpiNNaker2, native route, shard seam, after
      access).
4. **Keep the SpiNNaker2 option open cheaply.** Write P0's kernel as the
   header-only kernel core so that the same body can later run on a PE. Watch
   Sandia's Kokkos backend; do not plan on it.
5. **Do not port the dense O(H²) loops to Kokkos.** Port the post-M2 sparse
   forms.

## 12. Phased plan

### P0: one kernel on OpenMP (feature `kokkos`, off by default)

- **Kernel:** `izh_transition`, the hidden-layer Izhikevich/AARNN soma update
  in `update_izh_layer_cpu`, together with the output-layer twin.
- **Why this kernel:**
  - It runs in every AARNN network.
  - It is already a pure function in `neuron_kernels.rs`, with existing
    OpenCL/CUDA mirrors to compare against.
  - It uses only f64 multiply/add, comparisons and clamps: no
    transcendentals, reductions or randomness. That makes bit-exactness
    achievable on OpenMP, and later on CUDA (`--fmad=false`) and an M4F
    (soft-float). It is therefore the natural first "certified deterministic
    kernel".
  - It forces the main layout question (flattening the AoS
    `AarnnBioParams`).
  - The synaptic accumulation matters more for time, but its layout is about
    to change (M2) and it brings five more risks at once.
- **Work:**
  1. Create `crates/aarnn-kokkos-sys` with `build.rs` in both modes
     (section 5.2).
  2. Write the kernel core header `aarnn_kernels/izh.hpp` and an
     `extern "C"` function, `aarnn_kokkos_izh_step(batch*, n)`, over SoA
     pointers (v, u, threshold, refractory, current, the parameter SoA, flags,
     the fired output).
  3. In Rust, add `src/kokkos_compute.rs` (a safe wrapper, the `OnceLock`
     initialisation, the try-lock fallback) and a `ParamCache` for the
     per-neuron SoA, invalidated by growth.
  4. Add a start-up gate modelled on `verify_reference_equivalence`, but
     bitwise. On mismatch, fall back to Rust and log
     `[compute.backend] transition=CPU_reference_fallback reason=kokkos_equivalence`.
- **Equivalence tests:**
  - Compare `to_bits()` for every output field against Rust `izh_transition`.
  - Inputs: at least 10⁸ random transitions per architecture, plus curated
    edge cases:
    - non-finite state and current;
    - sanitise resets;
    - refractory-blocked crossings;
    - threshold clamps;
    - every preset;
    - dt values giving 1, 2 and 64 sub-steps.
  - Run `runner_step_bench` digests with and without `NM_COMPUTE_BACKEND=kokkos`:
    - at least 200 steps on a small network with growth and pruning events;
    - 50 steps on a read-only copy of a shared-brain snapshot.

    The digests must be equal.
- **Concurrency test.** Two networks step concurrently in one process (one
  Kokkos, one Rust) while a third thread loads a large network. No step may
  wait on Kokkos longer than the fallback threshold, and results must equal
  solo runs.
- **Benchmark** (`examples/kokkos_izh_bench.rs`):
  - Inputs: the same flattened SoA buffers for every arm, with realistic
    preset heterogeneity taken from a snapshot.
  - Arms:
    - (a) Rust serial;
    - (b) Rust Rayon;
    - (c) Kokkos OpenMP;
    - (d) the current production path (AoS plus `from_preset`), for context.
  - Sizes: 10³ to 10⁶ neurons.
  - Thread counts: 1 up to all cores.
  - Report: median and p95 per call, ns per neuron, parallel efficiency, and
    dispatch overhead at small sizes.
  - Hosts:
    - the laptop (i9-9880H, 8 cores, 16 threads);
    - one qc host (Falkor, 46 cores; binaries copied in, short runs under a
      `systemd-run --user --scope -p MemoryMax` cap, within the host budget
      and Gail priority);
    - one sm host (Xeon, CPU only).
- **Acceptance:**
  - 0 bit mismatches on x86_64 and aarch64;
  - equal digests;
  - the no-blocking test passes;
  - feature off means no new dependencies and an unchanged binary;
  - build cost reported.

  P0 is a success even at speed parity. Its purpose is to measure integration
  cost and dispatch overhead. A speed-up is not expected (section 4.3).
- **Stop criteria:**
  - bit-exactness cannot be achieved on aarch64 or x86_64;
  - the no-blocking rule needs more than the try-lock;
  - Kokkos dispatch overhead is more than twice Rayon's at production layer
    sizes (10³–10⁴), with no way to amortise it by fusing kernels.

### P1: wider kernels (after M2 compact state; D-SW-003 informs the sparse form)

- **P1a (CPU, OpenMP), in order:**
  1. synaptic filter, Mg block and active dendrite, fused with the soma (Q3
     decides their profile);
  2. STP update;
  3. synaptic accumulation over CSR with delays, attenuation, release hash and
     STP scale, bit-exact through preserved row order, plus `ReleasedEvent`
     compaction by `parallel_scan`;
  4. STDP/triplet proposals into a command buffer;
  5. local gap-junction coupling with a sorted cell list;
  6. row and column scaling and Dale passes.

  Each kernel gets the P0 treatment (gate, bitwise or declared-tolerance
  tests, digest runs, benchmark arm).
- **P1b (CUDA on sm hosts), conditional on Q4.**
  - Device-resident state (section 5.3), with deterministic kernels compiled
    with `--fmad=false`.
  - Compare against the existing OpenCL/NVRTC kernels on the same GPU.
  - FP64 on the RTX 3060 runs at 1/64 of f32 rate, so only memory-bound
    kernels are expected to gain.
  - Retire the duplicate OpenCL C and CUDA C sources only if Kokkos is no
    worse on every measured kernel.

### P2: SpiNNaker2 (when access or a usable emulator exists)

- **P2a (no hardware):**
  - Build the kernel core for M4F.
  - Run QEMU equivalence (bit-exact soft-float).
  - Measure cycles per neuron on an M4F board.
  - Publish a measured version of the table in 8.2.
  - Check whether py-spinnaker2's custom-model interface can carry the
    AARNN neuron and synapse state.
- **P2b (hardware):**
  - Run one AARNN layer as a custom py-spinnaker2 model on one chip or board.
  - Compare spike trains and state digests against the Rust reference
    (bit-exact for the f64 mul/add kernels; Q3 decides `exp`).
  - Measure the host-to-board growth reconfiguration latency (R6).
- **P2c:** a SpiNNaker2 "worker" adapter at the shard seam, bridging spike
  batches (M5) to the board's UDP link, with placement treating the board as
  a node. Re-evaluate Sandia's Kokkos backend if it has been published.

### P3: swarmhpc provisioning

- Vendored Kokkos (OpenMP) in the standard `.deb` for amd64 and arm64.
- Role variables for backend and threads.
- Opt-in per host through `host_vars`.
- Then `engine_runtime` gains `kokkos` only after P1a shows a measured gain
  on production networks.
- The CUDA package variant only with P1b.

### Cost and benefit per phase

| Phase | Cost (ESTIMATE) | Benefit | Gate to continue |
|---|---|---|---|
| P0 | About 1–1.5 engineer-weeks. One extra CI job (label-triggered). Kokkos adds minutes to clean builds. Small, capped benchmark runs on one qc and one sm host | Retires build, FFI, layout, determinism, thread and non-blocking risks. Removes the per-neuron `String` allocation (benefits Rust too). First certified-deterministic kernel. Real dispatch data for Rayon tuning | Acceptance and stop criteria above |
| P1a | About 4–6 weeks, after M2 | CPU speed-up hypothesis ≤ 1.3× over Rayon on the same layout: to be measured, not promised. Shared SoA, CSR and ring adapters | Measured gain on production networks; digests equal |
| P1b | About 2–4 weeks | A possible GPU gain for memory-bound kernels. A possible reduction from three kernel sources to two | GPU time available (Q4); no worse than OpenCL |
| P2a | About 1–2 weeks plus a small board purchase | Measured SpiNNaker2 fit; an M4F-certified kernel core | Owner wants hardware access (Q5) |
| P2b–c | About 2–4 months; hardware or allocation cost | A third scaling substrate (neuromorphic), about 3 k AARNN neurons per chip at full biology (ESTIMATE) | Measured fit and reconfiguration latency acceptable |
| P3 | About 3–5 days (OpenMP); +3 days (CUDA variant) | Fleet-wide opt-in | P1a gain shown |

## 13. Risks

- **R1. Two implementations drift.** Mitigation:
  - Rust stays authoritative;
  - every Kokkos kernel has a start-up gate and bitwise or tolerance tests in
    CI;
  - the kernel core is transliterated with tests generated from Rust.
- **R2. Silent FMA or fast-math** in C++ or CUDA builds. Mitigation: flags
  are pinned in `build.rs`, and a test fails if contraction changes a known
  vector.
- **R3. Thread oversubscription** between OpenMP, Rayon and tokio.
  Mitigation: one budget and one pinning owner, measured in P0.
- **R4. Blocking across networks** through Kokkos' process-wide instance.
  Mitigation: the try-lock fallback for bit-exact kernels, and
  `partition_space` evaluated in P1.
- **R5. CI and memory load** from C++ builds. Mitigation: a label-triggered
  job, cached installs, and at most two heavy builds at once.
- **R6. SpiNNaker2 reconfiguration under growth.** Continuous growth needs
  online writes of synaptic rows and router entries. No public py-spinnaker2
  API for this was found. P2b measures it.
- **R7. Dependency on an unreleased backend.** Sandia's Kokkos neuromorphic
  backend may never be public or suitable. Mitigation: the design does not
  depend on it.
- **R8. GPU contention with Gail.** P1b runs only with explicit GPU
  allocation.

## 14. Open questions for the owner

1. **Q1. Source of the SpiNNaker2 claim.** What was the source for
   "SpiNNaker2 is now supported by Kokkos"? This research found only Sandia's
   in-progress backend (section 3.1). A newer link would change section 8.4.
2. **Q2. C++ in a Rust-first engine.** Is C++ acceptable in the engine,
   confined to `crates/aarnn-kokkos-sys` and one FFI module, given the
   "prefer Rust" directive?
3. **Q3. Transcendentals.** Adopt a project-owned, correctly rounded
   `exp`/`ln`, used by the Rust reference and every backend, so that
   transcendental kernels can be bit-exact everywhere? That changes today's
   digests once, by at most 1 ulp per call. Or accept `FastBiological`
   tolerance for those kernels on non-glibc targets (CUDA, M4F)?
4. **Q4. GPU time for AARNN.** Can sm00/sm01 (RTX 3060) or n1sdp give
   AARNN any GPU time or memory without displacing Gail's model layers? If
   not, P1b is parked. Also, what is n1sdp's GPU model?
5. **Q5. SpiNNaker2 access and P2a spend.** Should SpiNNaker2 access be
   pursued, and through which channel: a JSC JUBIS allocation, TU Dresden
   remote boards, a Sparxity purchase, or contact with Sandia? This design
   contacted no one. Is a small Cortex-M4F board purchase for P2a cycle
   measurements approved?
6. **Q6. f64 on SpiNNaker2.** Keep software f64 on the M4F (exact, about
   10–30 neurons per PE)? Or allow hardware f32 and the exp accelerator
   (about 5–10× denser, but a precision change)? The default in this design
   is f64.
7. **Q7. Real time on SpiNNaker2.** Is slower-than-real-time operation
   acceptable there? It raises neurons per PE until SRAM binds.
8. **Q8. P0 benchmark hosts.** Which qc host and which sm host may run the
   short P0 benchmarks, and in what time window, within the host budget and
   Gail priority?
9. **Q9. Ordering.** Should P1 wait for M2 compact state, as recommended, or
   run alongside it?

## 15. Sources

Kokkos:

- Kokkos project and blog: <https://kokkos.org>, <https://kokkos.org/blog/>
- Releases and CHANGELOG: <https://github.com/kokkos/kokkos/releases>,
  <https://github.com/kokkos/kokkos/blob/develop/CHANGELOG.md>
- Requirements: <https://kokkos.org/kokkos-core-wiki/get-started/requirements.html>
- Architecture options: <https://github.com/kokkos/kokkos/blob/develop/cmake/kokkos_arch.cmake>
- `partition_space`: <https://kokkos.org/kokkos-core-wiki/API/core/spaces/partition_space.html>
- Kokkos Kernels and Tools: <https://github.com/kokkos/kokkos-kernels>,
  <https://github.com/kokkos/kokkos-tools>
- HPSF Core stage: <https://kokkos.org/blog/2026-09-kokkos-graduates-to-hpsf-core/>
- Ubuntu packages: <https://packages.ubuntu.com/search?keywords=kokkos&searchon=names&suite=all&section=all>

Kokkos and neuromorphic hardware:

- KUG 2026 report: <https://kokkos.org/blog/2026-03-kug-report/>
- KUG 2026 programme: <https://kokkos.org/blog/kug-2026-program-announced/>
- The talk: <https://youtu.be/YESNZBW57SA>
- Memory Space Instances discussion: <https://github.com/kokkos/kokkos/issues/9195>

Sandia SpiNNaker2:

- <https://www.sandia.gov/news/publications/hpc-annual-reports/article/advancing-neuromorphic-computing-at-the-neural-exploration-and-research-lab/>
- <https://www.sandia.gov/ccr/news/sandia-deploys-spinnaker2-neuromorphic-system/>

SpiNNaker2 hardware and software:

- Chip paper (July 2026): <https://arxiv.org/abs/2607.24396>
- System paper (2024): <https://arxiv.org/abs/2401.04491>
- TU Dresden overview: <https://tu-dresden.de/ing/elektrotechnik/iee/hpsn/spinnaker2/at-a-glance>
- py-spinnaker2: <https://spinnaker2.gitlab.io/py-spinnaker2/index.html>,
  <https://zenodo.org/records/21776585>
- JUBIS and Sparxity:
  <https://www.supercomputing.news/emerging/sparxity-spinncloud-julich-jubis-spinnaker2>,
  <https://www.datacenterdynamics.com/en/news/spinncloud-rebrands-to-sparxity-announces-cluster-deployment-at-j%C3%BClich-center-in-germany/>
- Access (mailing list): <https://groups.google.com/g/spinnakerusers/c/FrU4ybq0LDg>
- Structural plasticity on SpiNNaker: <https://www.frontiersin.org/articles/10.3389/fnins.2018.00434/text>

Rust interoperability:

- Krokkos: <https://events.academiccloud.de/event/143/contributions/511/>,
  <https://zenodo.org/records/18846952>
- poc-kokkos-rs: <https://github.com/imrn99/poc-kokkos-rs>

Repository:

- Kernels: `src/neuron_kernels.rs`, `src/aarnn/dynamics.rs`,
  `src/aarnn/plasticity.rs`
- Runner: `src/runner.rs` (`Runner` fields at about line 2219,
  `update_izh_layer_cpu`, `run_legacy_biological_kernel`)
- Device paths: `src/cl_compute.rs`, `src/gpu_api.rs`
- Benchmark: `examples/runner_step_bench.rs`
- Specification: `docs/specifications/distributed-whole-brain-emulator-v1.1.md`
  (sections 8.3, 8.5, 9.4; line 806)
- Plans: `docs/execplans/rpi5-cluster-viability.md`,
  `docs/execplans/biomimetic-drosophila.md` (D35, D37, D-SW-003)
- swarmhpc: `swarmhpc/ansible/roles/aarnn_native_node`,
  `group_vars/sm_amd64.yml`
