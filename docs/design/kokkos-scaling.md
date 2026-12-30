# Scaling AARNN: Kokkos evaluated, a Rust kernel core, and the SpiNNaker2 path

Status: research and design only. Nothing is implemented, nothing was
compiled, and no hardware was touched.

- First version: 15 December 2026.
- Revised the same day after the owner answered two questions:
  - "prefer rust throughout where possible";
  - seeking SpiNNaker2 board access is optional and low priority.
- Later the same day the owner decided Q10 ("drop kokkos") and Q2 ("use exp
  for bit-exact results everywhere": option a, the pure-Rust `libm`
  transcendentals on every target, host included).
- The plan in section 12 needs the owner's go-ahead before P0 starts.

Owner request:

> "where relevant and appropriate across the neuralmimicry infrastructure
> ensure Kokkos (https://kokkos.org) is implemented/supported. The reason is
> that SpiNNaker2 is now supported by Kokkos and it could well be an
> opportunity to have multiple ways to scale AARNN."

## Summary

- **Kokkos today.** Kokkos 5.3.1 (3 December 2026) is a mature C++20
  performance-portability library from the High Performance Software
  Foundation (HPSF).
  - Backends: Serial, OpenMP, Threads, HPX, CUDA, HIP, SYCL, OpenACC and
    NextSilicon.
  - Licence: Apache-2.0 WITH LLVM-exception.
- **SpiNNaker2 and Kokkos: the claim is weaker than stated.** No Kokkos
  release, branch or backend supports SpiNNaker2 as of 15 December 2026.
  - Sandia National Laboratories, which runs a 1,152-chip SpiNNaker2 system,
    presented "ongoing work toward a Kokkos backend targeting
    neuromorphic/heterogeneous systems" in March 2026. At that point it had
    early `deep_copy` support and was working toward `parallel_for`.
  - There is no public code, documentation or licence for it.
- **Recommendation: do not adopt Kokkos now.** Under "prefer Rust
  throughout", Kokkos must buy something Rust cannot (section 5.4). Today it
  does not:
  - on the CPU, Rayon over a structure-of-arrays (SoA) layout, with stable
    SIMD, covers what Kokkos OpenMP would;
  - its real advantage, mature single-source f64 GPU kernels across vendors,
    needs GPU time that Gail owns and GPU vendors we do not have;
  - its SpiNNaker2 support does not exist.

  Section 5.4 lists the three conditions that would reopen it, and
  Appendix A keeps the evaluated Kokkos design for that case.
- **The shared kernel core is Rust:** a `no_std`, allocation-free crate,
  `crates/aarnn-kernel-core`.
  - The host engine (serial and Rayon) uses it.
  - It also builds for SpiNNaker2's ARM Cortex-M4F processing elements (PEs)
    through Rust's `thumbv7em-none-eabihf` target, with the same hard-float
    ABI as the vendor's C build.
  - Bit-exactness across x86_64, aarch64 and the Cortex-M4F rests on two
    facts: Rust never fuses floating-point operations, and f64 `+ − × ÷` are
    correctly rounded in hardware and in Rust's soft-float builtins. The
    one exception is transcendentals: the owner chose (Q2, 15 Dec) the
    pure-Rust `libm` on every target, so those are bit-exact too.
- **SpiNNaker2 is a low-priority, never-blocking track.**
  - A PE binary is an ELF image linked with the vendor's `qpe.ld`: 32 KB
    instruction memory (ITCM) for code, 96 KB data memory (DTCM). It is
    built against public headers plus three prebuilt C libraries (SARK2
    firmware, common, drivers), then converted to a `.mem` image.
  - A Rust `staticlib` can meet this, and most of it can be checked without
    hardware. The risks are real: a 32 KB code budget, closed prebuilt
    libraries, a vendor synapse pipeline too coarse for AARNN (it must be
    replaced), and a Python host loader. They are stated in section 8.5.
  - At full f64 biology, an estimated 10–30 AARNN neurons fit per PE at real
    time, against about 1,000 simplified LIF neurons per PE in the vendor's
    figures.
- **P0: move `izh_transition` into the Rust kernel core.**
  - Flatten the per-neuron parameters into an SoA cache. That also removes a
    `String` allocation per neuron per step.
  - Benchmark serial, Rayon and stable-SIMD arms on the laptop, a cpu-x host and
    a gpu-x host.
  - Prove bit-exactness across x86_64, aarch64 and `thumbv7em` (under QEMU).
  - No hardware access is needed for any phase except an optional P2c.
- **Elsewhere in the estate,** Kokkos is not appropriate: Gail, nmstt, Tracey,
  Conductor, NMC, Refiner, Customers, Billing, nmchain, AMES and the Webots
  physics work (section 9).

## 1. Constraints this design must respect

- **Prefer Rust throughout where possible** (owner, 15 December, and
  25 November). New code is Rust. C appears only where a vendor runtime
  forces it, and then only as thin glue.
- **Biomimicry first** (owner, 9 December). No kernel is simplified or
  downgraded in precision to gain speed. Every path runs the full kernels. It
  matches the Rust reference bit for bit where feasible, and otherwise within
  a stated tolerance, with tests.
- **Growth is always on** (owner, 11 December). A path that cannot follow
  topology changes every step is not a path.
- **Non-blocking networks** (owner, 7 and 15 December). Loading or running
  one network must never block another, including inside one process.
- **Rust is authoritative.** `AGENTS.md` and the specification
  (`docs/specifications/distributed-whole-brain-emulator-v1.1.md`) make the
  Rust implementation the single authoritative engine. Section 8.3 defines
  two numerical profiles:
  - `DeterministicReference`: exact digests, deterministic CPU kernels, and
    only certified GPU kernels;
  - `FastBiological`: a declared tolerance.

  Section 8.5 is NON-NEGOTIABLE: no bitwise claim while state depends on
  platform f64 transcendentals, unordered reductions or uncertified GPU
  kernels.
- **One concurrency budget** (specification line 806). No new thread pools
  beside Rayon and tokio.
- **Self-hosted CI only.** The X64 Verify job (about 85 minutes) must not
  grow.
- **Heavy builds.** At most two heavy builds at once. No builds on cpu-x hosts.
- **GPUs belong to Gail.** gpu-a/gpu-b (RTX 3060) and llm-host serve Gail's LLM
  pool. The owner's rules "Gail priority" and "maximise model size" apply.
- **SpiNNaker2 access is optional and low priority** (owner, 15 December).
  No phase may block on hardware access.

## 2. What Kokkos is today

| Item | Fact (Dec 2026) | Source |
|---|---|---|
| Current release | 5.3.1 (3 Dec 2026); 5.3.0 (11 Nov 2026). Semantic versioning since 5.0 | [releases](https://github.com/kokkos/kokkos/releases), [semver post](https://kokkos.org/blog/2025-07-08-aligning-with-semver/) |
| Governance | HPSF Core-stage project since September 2026 | [blog](https://kokkos.org/blog/2026-09-kokkos-graduates-to-hpsf-core/) |
| Backends in `core/src` (develop) | Serial, OpenMP, Threads, HPX, CUDA, HIP, SYCL, OpenACC, NextSilicon (new in 5.3.0). OpenMPTarget was removed in 5.0 | [develop tree](https://github.com/kokkos/kokkos/tree/develop/core/src), [CHANGELOG](https://github.com/kokkos/kokkos/blob/develop/CHANGELOG.md) |
| Language and build | C++20 required since 5.0.0. CMake ≥ 3.22; ≥ 3.25.2 for CUDA with C++20 | CHANGELOG 5.0.0 |
| Compilers (5.x) | GCC ≥ 10.4, Clang ≥ 14, NVCC ≥ 12.2, NVC++ ≥ 22.3, ROCm ≥ 6.2, ARM/Clang ≥ 20.1 | [requirements](https://kokkos.org/kokkos-core-wiki/get-started/requirements.html) |
| Licence | Apache-2.0 WITH LLVM-exception (Core, Kernels, Tools) | [LICENSE](https://github.com/kokkos/kokkos/blob/develop/LICENSE) |
| Arm | `Kokkos_ARCH_ARMV80/81/84/84_SVE`, `A64FX`, `ARMV9_GRACE`, `ARMV9_VERA`, `NATIVE`. aarch64 OpenMP through GCC/libgomp | [kokkos_arch.cmake](https://github.com/kokkos/kokkos/blob/develop/cmake/kokkos_arch.cmake) |
| NVIDIA | Pascal through Blackwell and Rubin (`AMPERE86` covers the RTX 3060) | same |
| Kokkos Kernels and Tools | Dense and sparse BLAS, batched and graph kernels; profiling and tuning hooks (NVTX/nsys, VTune, Caliper connectors) | [kokkos-kernels](https://github.com/kokkos/kokkos-kernels), [kokkos-tools](https://github.com/kokkos/kokkos-tools) |
| Distribution | Ubuntu `libkokkos-dev`: 3.7.01 on 24.04, 5.0.2 on 26.04; Spack; vendored CMake | [packages.ubuntu.com](https://packages.ubuntu.com/search?keywords=kokkos&searchon=names&suite=all&section=all) |
| Rust | No Kokkos crate on crates.io. Krokkos (CEA and Télécom Paris; extends `cxx`) is experimental and has no public repository. `poc-kokkos-rs` is a pure-Rust look-alike over Rayon | [Krokkos talk](https://events.academiccloud.de/event/143/contributions/511/), [poc-kokkos-rs](https://github.com/imrn99/poc-kokkos-rs) |

## 3. SpiNNaker2 and Kokkos: what is actually true

### 3.1 The claim

The claim is that "SpiNNaker2 is now supported by Kokkos". **Verdict: not
supported, as of 15 December 2026.** There is a credible research effort.

1. **No backend in Kokkos.**
   - Backend directories on `develop`: Cuda, HIP, HPX, NextSilicon, OpenACC,
     OpenMP, SYCL, Serial, Threads.
   - The CHANGELOG for 4.7 through 5.3.1 does not mention SpiNNaker or
     neuromorphic hardware.
   - A code search of the kokkos organisation for "spinnaker" returns
     nothing.
2. **Sandia's work in progress.**
   - "Neuromorphic Integration into the Kokkos Ecosystem" (Bradley Theilman,
     Sandia) was given at the Kokkos User Group meeting on 20 March 2026
     ([programme](https://kokkos.org/blog/kug-2026-program-announced/),
     [video](https://youtu.be/YESNZBW57SA)).
   - The [field report](https://kokkos.org/blog/2026-03-kug-report/) calls it
     "ongoing work toward a Kokkos backend targeting neuromorphic/heterogeneous
     systems", with early `deep_copy` support and work toward
     `parallel_for`.
   - SpiNNaker2 is not named. It is inferred from two facts:
     - Sandia operates NERL Braunfels (24 boards × 48 chips, 175 M neurons,
       early 2025), where its early work "has focused on numerical simulation
       codes"
       ([Sandia](https://www.sandia.gov/news/publications/hpc-annual-reports/article/advancing-neuromorphic-computing-at-the-neural-exploration-and-research-lab/)).
     - A Sandia author co-authors py-spinnaker2.
3. **Kokkos developers anticipate it.** A 16 June 2026 comment in the
   "Memory Space Instances" design issue asks "Are there issues around
   NextSilicon/Cerebras/Spinnaker?" and answers "Don't think so"
   ([kokkos#9195](https://github.com/kokkos/kokkos/issues/9195)).
4. **The vendor says nothing about Kokkos.** SpiNNcloud renamed itself
   Sparxity in October 2026. It installed JUBIS at the Jülich Supercomputing
   Centre (656,640 cores, about 4,320 chips) and ships its own sparse-kernel
   software, "sparta". It does not mention Kokkos
   ([report](https://www.supercomputing.news/emerging/sparxity-spinncloud-julich-jubis-spinnaker2),
   [DCD](https://www.datacenterdynamics.com/en/news/spinncloud-rebrands-to-sparxity-announces-cluster-deployment-at-j%C3%BClich-center-in-germany/)).

So the accurate statement is: *Sandia is building an experimental Kokkos
backend for neuromorphic and heterogeneous hardware, very probably for its
SpiNNaker2 system. It is unreleased, undocumented and unlicensed publicly,
and its execution model is unknown* (Q1).

### 3.2 SpiNNaker2 in brief

| Item | Value | Source |
|---|---|---|
| PE | ARM Cortex-M4F with a single-precision FPU only (no f64 hardware); 150 MHz at 0.5 V or 300 MHz at 0.8 V, DVFS per PE | [chip paper, Jul 2026](https://arxiv.org/abs/2607.24396) |
| PE SRAM | 128 kB per PE. The vendor linker script splits it into 32 KB ITCM (code and read-only data) and 96 KB DTCM (data, stack, heap, the data-specification and error-log regions) | chip paper; [snn-core `qpe.ld`](https://gitlab.com/spinnaker2/snn-core) |
| PE accelerators | exp/log (s16.15, s0.31, f32; 7–22 cycles); 16×4 int8/int16 MAC array; KISS64 PRNG per PE; one true random number generator (TRNG) per chip | chip paper |
| Chip | 152 PEs (38 quads), GF 22FDX, 102 mm²; 2 LPDDR4 interfaces (up to 4 GB each, 25.6 Gbit/s raw each) | chip paper |
| DRAM fitted | 2 GB per chip; 48 chips per board | [system paper, 2024](https://arxiv.org/abs/2401.04491) |
| Event routing | Router with 16 K entries; multicast packets with a 32-bit key and up to 128-bit payload; 6 chip-to-chip links; 1 GbE UDP host link | chip paper |
| Vendor SNN figures | > 150 k LIF neurons and > 1.8 G synaptic events/s per chip at a 1 ms step; f32 neuron updates | chip paper |
| Systems | TU Dresden: about 5 M cores, 35 k chips. Sandia Braunfels: 1,152 chips. JSC JUBIS: about 4,320 chips | [TU Dresden](https://tu-dresden.de/ing/elektrotechnik/iee/hpsn/spinnaker2/at-a-glance), Sandia, JSC report |
| Software | Device runtime [snn-core](https://gitlab.com/spinnaker2/snn-core) (Apache-2.0; C, CMake, `arm-none-eabi-gcc`); [py-spinnaker2](https://spinnaker2.gitlab.io/py-spinnaker2/index.html) (Apache-2.0, [0.8.0 on Zenodo](https://zenodo.org/records/21776585)), which builds device code itself; ports of the SpiNNaker1 Python tool chain in progress (SpiNNMan2, PACMAN2, SpiNNMachine2); sPyNNaker not ported | GitLab group `spinnaker2`, chip paper |
| Without hardware | py-spinnaker2's Brian2 backend checks the semantics of its built-in models only. No public PE emulator | py-spinnaker2 docs |
| Access | JSC allocation; TU Dresden project-based access; purchase from Sparxity. **Optional and low priority for us** (owner, 15 December) | JSC report, [spinnakerusers](https://groups.google.com/g/spinnakerusers/c/FrU4ybq0LDg) |

## 4. AARNN today

### 4.1 Execution paths that exist (origin/main, 19c3c3a6)

| Path | Where | Notes |
|---|---|---|
| Serial CPU reference | `src/neuron_kernels.rs`, `src/aarnn/*.rs` | Pure functions (`lif_transition`, `izh_transition`, `graded_transition`, `apply_synaptic_filter`, `stp_step`, ...). The natural seed of the kernel core. |
| Rayon CPU | `src/runner.rs` (`parallel`) | Parallel over post-synaptic rows, gated by `can_parallel_light` and `NM_SIM_PAR_*`. |
| OpenCL and CUDA | `src/cl_compute.rs`, `src/gpu_api.rs` (`opencl`, `cuda`) | Two hand-maintained C device sources mirror the Rust kernels: `PROGRAM_SOURCE` (OpenCL C) and `CUDA_PROGRAM_SOURCE` (NVRTC through `cudarc`, `compute_75`, default `--fmad`). A start-up gate (`verify_reference_equivalence`) allows 1e-12 to 1e-10 absolute error. Buffers are written and read every step. |
| wgpu | aarnn_rust uses wgpu only for the egui renderer | The "WGSL scaffold" is the legacy monorepo crate `aarnn/` (`update_energies_gpu`, wgpu 0.20). Standard WGSL has no f64. wgpu 31's native-only `SHADER_F64` enables f64 in SPIR-V shaders on Vulkan only. |
| Sparse backend | `crates/aarnn-explorer` | Non-AARNN neuron (open decision D-SW-003). Whole-CNS fly and vision wait on it (biomimetic-drosophila D35, D37). |
| Stable shard executor | `src/shard_executor.rs` and related | Deterministic reference fabric; no AARNN biology yet. |
| Distributed layer shards | `src/distributed.rs`, `src/layer_shard.rs` | Whole-layer shards, spike batches, routed delivery (M5). |
| FPAA / analogue | `crates/aarnn-ames`, `crates/aarnn-fpaa-orchestrator` | Circuits verified against the engine's Rust functions. |

The toolchain is pinned to stable Rust 1.92.0, edition 2024
(`rust-toolchain.toml`).

### 4.2 Data layout: AoS or columnar?

Mostly columnar per layer, with three exceptions.

- **Columnar (structure of arrays), contiguous `ndarray`.** Per layer:
  - `v_h`, `u_h`, `thr_offset_h`, `izh_refr_h`;
  - `syn_ampa_h`, `syn_nmda_h`, `syn_gaba_h`;
  - `dend_ca_h`, `dend_plateau_h`, `rate_ema_h`;
  - `x_pre_h`, `x_post_h`, `stp_u_h`, `stp_x_h`;
  - `last_spk_h`, `rate_h`.

  Each is a `Vec<Array1<_>>`, one contiguous array per layer. Per-synapse
  `syn_ax_len`, `syn_den_len` and `syn_myelin` are flat `Vec<f32>`. Kernel
  core functions take these as `&[f64]`/`&mut [f64]` slices directly.
- **Dense row-major weights.**
  - `w_in`, `w_hh_fwd`, `w_hh_bwd`, `w_hh_rec`, `w_gap` and `w_out` are
    `Array2<f64>` of (post × pre).
  - They are also the scaling problem: 8 B × H² per matrix, about 34 B per
    hidden² entry with counters, and 1.3–1.6 ns per hidden² entry per step
    (D35).
  - M2 "compact state" in `docs/execplans/rpi5-cluster-viability.md`
    replaces low-density blocks with sparse storage.
- **AoS exception 1: per-neuron parameters.**
  - `bio_h: Vec<Vec<AarnnBioParams>>` holds about 55 fields per neuron,
    including a `String`.
  - `update_izh_layer_cpu` calls `IzhikevichParams::from_preset(&preset, dt)`
    per neuron per step. That calls `to_uppercase()`, so it allocates per
    neuron per step in the hot loop.
  - A flattened SoA `ParamCache`, rebuilt when growth adds or removes
    neurons, fixes this bit-identically.
- **AoS exception 2: jagged connectivity.** `recv_*` are
  `Vec<Vec<Vec<(usize, usize)>>>`. Kernels need CSR, as `CLSparseBuffers`
  builds for OpenCL.
- **AoS exception 3: spike history.** `spk_hist_h` is a
  `VecDeque<Array1<i8>>` per layer. Kernels need a contiguous ring of
  (hist_len × n) with a head index.

### 4.3 Where step time goes

- The dense matrices dominate: O(H²) bookkeeping and accumulation.
  - About 1.3–1.6 ns per hidden² entry per step: 135–148 ms for the 12 k fly
    networks on the laptop.
  - Strided gathers in `Runner::step/i_h0/accum`.
  - `connection_presence_rows` scans, about 1 ms on cpu-c.
  - The host is memory-bandwidth bound with idle cores.
- Per-neuron transitions are O(H) and a small share of the step.
- The largest levers are algorithmic and already planned:
  - M1: copy discipline;
  - M2: compact state;
  - M4: sub-layer shards;
  - M5: routed spikes;
  - D-SW-003: a sparse backend with AARNN dynamics.

  No parallel backend turns O(H²) work into O(nnz) work.

### 4.4 Determinism status

- Stochastic release is counter-based (`release_draw(synapse, time_step)`, a
  64-bit multiply hash). It is identical on every target.
- Rayon paths are post-centric gathers with per-row serial sums, and there
  are no float atomics.
- Rust never contracts a × b + c into a fused multiply-add unless
  `mul_add` is called, and has no fast-math mode. Basic f64 operations
  therefore give identical bits on x86_64 and aarch64.
- Transcendentals sit in the per-neuron hot path:
  - `MgBlock::unblocked_fraction` calls `exp` per neuron per step;
  - `apply_active_dendritic_compartment` computes two `exp(-dt/tau)` per
    call.

  On the host these call the platform libm (glibc). A `no_std` target has no
  `f64::exp` at all on stable Rust. That was the crux of Q2, now decided:
  `libm` everywhere (section 5.2).

## 5. The Rust kernel core and the per-node path

### 5.1 `crates/aarnn-kernel-core`

- **Attributes:** `#![no_std]`, no `alloc`, no panics on the hot path, no
  `core::fmt`. Licence MIT, like the repository.
- **Content:** pure functions on scalars and slices, f64 throughout, ported
  one at a time from `src/neuron_kernels.rs` and `src/aarnn/*.rs`:
  - neuron transitions: `izh_transition`, `lif_transition`,
    `graded_transition`;
  - synaptic: the filter and Mg block, the active dendrite;
  - presynaptic: `stp_step`, `release_draw`/`should_release`;
  - per-row accumulation over CSR;
  - STDP/triplet proposals.
- **Users:**
  1. **The host engine.** `neuron_kernels.rs` re-exports the core, so moving
     code is bit-identical on the host by construction. Rayon calls the same
     functions over SoA chunks.
  2. **Any device or offload path.** OpenCL and CUDA C stay mirrors, as
     today. A Rust GPU path would compile the core itself (section 5.3).
  3. **A SpiNNaker2 PE application,** built for `thumbv7em-none-eabihf` with
     `-C target-cpu=cortex-m4` (section 8.5).
- **Code-size discipline for the PE:**
  - `panic = "abort"` and a panic handler without formatting;
  - `opt-level = "s"`, LTO, `codegen-units = 1`;
  - CI reports the `.text` size of a reference PE link against the 32 KB ITCM
    budget.

### 5.2 Numerics across targets

- **Basic operations.** f64 `+ − × ÷`, comparisons, `sqrt` and conversions
  are correctly rounded IEEE-754 operations:
  - in hardware on x86_64 and aarch64;
  - in software on the Cortex-M4F, through Rust's `compiler_builtins`
    (ported from LLVM compiler-rt) or libgcc, whichever the linker binds.

  So the f64 multiply-add kernels should match bit for bit on all three. P0
  and P2a test this rather than assume it.
- **Methods missing from `core`.** On stable 1.92, `core` lacks some float
  methods (`ceil`, `floor`, `exp`, `ln`; the `core_float_math` feature is
  unstable). The core uses the `libm` crate for these: pure Rust, MIT,
  0.2.16, maintained in rust-lang/compiler-builtins. Exact operations
  (`ceil`, `floor`, `trunc`, `sqrt`) are bit-identical to std by definition.
  `izh_transition` needs only `ceil` (sub-step count), so P0 changes no
  digests.
- **Transcendentals (Q2).** One kernel body for host and PE means one `exp`.
  Two choices:
  - **(a) `libm::exp` everywhere,** host included. The results are then
    bit-exact on x86_64, aarch64, the Cortex-M4F, and on any Rust GPU path
    that compiles the same code without FMA. The `DeterministicReference`
    profile can then cover the synaptic filter and dendrite. Cost: today's
    host digests change once, because glibc's and libm's `exp` differ in the
    last bit for some inputs. That needs a versioned profile change at a safe
    boundary (specification 8.3).
  - **(b) Keep glibc on the host and `libm` on the PE,** with those kernels
    in `FastBiological` with a stated tolerance.

  The owner chose (a) on 15 December: "use exp for bit-exact results
  everywhere".
- **SIMD.** `std::simd` is still nightly-only, so it cannot be used on the
  pinned stable toolchain. Options are stable crates (`wide`, `pulp`,
  `fearless_simd`) or `core::arch` intrinsics (NEON, AVX2) without FMA.
  Lane-wise IEEE operations keep bit-exactness. The early exit in the
  Izhikevich sub-step loop becomes a lane mask, and tests check that frozen
  lanes are untouched.

### 5.3 Rust-native options for the per-node path

| Option | Status | Use |
|---|---|---|
| Rayon over SoA and CSR chunks | In use, stable | **The CPU path.** Tune `can_parallel_light` thresholds with P0 data; no new thread pool, so the non-blocking and one-budget rules hold unchanged. |
| Stable SIMD (`wide`/`pulp`/`fearless_simd`, `core::arch`) | Stable crates; `std::simd` is nightly-only | P0 benchmark arm. Adopt per kernel if measured worthwhile. |
| OpenCL (`opencl3`) and CUDA through `cudarc` + NVRTC | Present. Kernels are C strings that mirror Rust | The existing GPU path. Kept as is; parked for AARNN while Gail owns the GPUs (Q3). |
| `cudarc` host + Rust-compiled kernels (`nvptx64-nvidia-cuda` Tier 2 `no_std`; NVIDIA's cuda-oxide and cutile-rs) | cuda-oxide is "early alpha" and needs a pinned nightly; cutile-rs runs on stable but uses a tile model. NVIDIA says "neither is production-ready" (September 2026). The older `rustc_codegen_nvvm` is being rebooted | Watch. If one matures, the kernel core could compile for the GPU too, and the CUDA C mirror could go. |
| wgpu with `SHADER_F64` | Native-only, Vulkan-only, slow f64 on consumer GPUs | Not proposed. The f64 kernels are a poor fit and there is no GPU time. |

Sources: [wgpu Features](https://docs.rs/wgpu/latest/wgpu/struct.Features.html),
[NVIDIA CUDA Rust tracks](https://developer.nvidia.com/blog/introducing-cuda-rust-two-tracks-for-writing-gpu-kernels/),
[Rust platform support](https://doc.rust-lang.org/nightly/rustc/platform-support.html),
[`std::simd` tracking issue](https://github.com/rust-lang/rust/issues/86656).

### 5.4 What Kokkos would buy that Rust cannot

1. **Mature, vendor-portable, single-source f64 GPU kernels** (CUDA, HIP,
   SYCL), with team and scratch abstractions, CUDA graphs and profiling
   tools.
   - Rust's options today: C mirrors through NVRTC or OpenCL (what AARNN
     does now), early-alpha NVIDIA-only Rust kernel compilers, or Vulkan-only
     wgpu f64.
   - This is a real gap. But it only matters if AARNN gets GPU time, which
     Gail owns (Q3), or the estate gains AMD or Intel GPUs. It has neither.
2. **New-hardware backends:** NextSilicon, and Sandia's neuromorphic backend
   if it is published.
   - The estate has no NextSilicon.
   - The neuromorphic backend is unreleased, and for spiking work the native
     route is better anyway (section 8.4).
3. **Kokkos Kernels.** AARNN's accumulation is a masked, delayed, stochastic
   gather, not a plain SpMV. Nothing there is needed.
4. **On the CPU: nothing material.** Rayon over SoA with SIMD does what Kokkos
   OpenMP does, without C++, FFI, a second thread pool, or the blocking risk
   of Kokkos' process-wide OpenMP instance.

**Recommendation: drop Kokkos from the plan now** and record it as evaluated
(Appendix A). Reopen it only if one of these holds:

- Sandia publishes a Kokkos backend for SpiNNaker2 that exposes the event
  fabric, and a P2 comparison measures it beating the native Rust route.
- AARNN gets GPU time on non-NVIDIA GPUs, or NextSilicon hardware.
- AARNN gets NVIDIA GPU time while the Rust GPU kernel options are still
  immature, and the OpenCL/NVRTC C mirrors prove too costly to maintain.

## 6. Mapping AARNN kernels onto parallel patterns

The patterns are the same in Rayon, SIMD or any GPU path. The kernel core
supplies the per-element bodies.

| Kernel | Pattern | Difficulty | Determinism | Notes |
|---|---|---|---|---|
| `izh_transition`, `lif_transition` | Parallel over neurons (SoA chunks) | Low | Bit-exact on all targets (no transcendentals) | P0. Sub-step loop (≤ 64) with early exit; SIMD with lane masks. |
| `graded_transition`, `graded_release` | Parallel over neurons | Low | Logistic `exp` (Q2) | With P1 neurons. |
| Synaptic filter and Mg block | Parallel over neurons, fused with the soma | Low | `exp` per neuron (Q2) | Decays from `precalculate_decays` passed as parameters. |
| Active dendrite | Parallel over neurons | Low | `exp(-dt/tau)` per call (Q2) | Hoisting invariant exps is bit-identical and a free win. |
| Synaptic accumulation (delays, attenuation, STP, stochastic release) | Parallel over post rows; serial inner loop over CSR in today's order | Medium–high | Bit-exact with the order preserved | The real hot loop. Port after M2 settles the layout; do not optimise the dense O(H²) form. |
| `ReleasedEvent` recording | Flag array, prefix sum, then fill | Medium | Deterministic order (post, list order) | Replaces per-thread `Vec` pushes. |
| `stp_step` | Parallel over presynaptic cells | Low | Exact | |
| STDP / triplet proposals | Parallel into exclusive command buffers; commit in canonical order (`commit_weight_proposals`) | Medium | Exact | Specification 9.4. |
| Row scaling and Dale passes | Rows or columns in parallel; per-row serial sums | Low | Exact | Sparse after M2. |
| Local gap-junction coupling | Sorted cell list, then parallel over neurons with a fixed neighbour order | Medium | Exact | Rebuilt on growth or movement. |
| `compute_delay_and_attenuation` | Parallel over synapses at topology change | Low | Exact (check the jitter hash) | Precompute, not per step. |
| Neuromodulator globals, brain-wide reductions | Serial Rust | n/a | | Cheap. |
| Connection presence and weight maintenance | Removed by M2 | n/a | | An algorithmic fix. |
| Growth, pruning, morphology, topology transactions | Host Rust only | n/a | | They own the topology generation that invalidates the SoA, CSR and ring caches. |

How the hard cases are handled:

- **Irregular sparse connectivity:** post-centric CSR gathers in today's
  order.
- **Spike queues and delays:** a spike-history ring plus per-synapse delay
  steps.
- **Growth changing topology:** generation-stamped caches that the host
  invalidates. A growth event costs one rebuild of the affected layer's
  caches.

## 7. Coexistence with the other paths

```
cluster level   orchestrator, placement, shards, routed spikes, backup  (unchanged)
                  |                                        |
node level      Runner step: Rust reference / Rayon /     SpiNNaker2 board as a
                SIMD, all calling aarnn-kernel-core;       "worker" at the shard seam,
                OpenCL/CUDA C mirrors (GPU, parked)        PE app calling the same
                  |                                        aarnn-kernel-core (Rust)
hardware        FPAA kernels through AMES and the orchestrator           (unchanged)
```

- **Rust and Rayon stay the default and the reference.** The kernel core is
  that reference, now usable off-host.
- **Cluster scaling is unchanged:** M1–M6 and D-SW-003.
- **FPAA is unchanged.** AMES verifies against the same Rust functions.
- **SpiNNaker2 enters at the shard seam, not the kernel seam.** Per-kernel
  offload over a 1 GbE UDP link would cost milliseconds per call against a
  1 ms step. A board must own whole layers or shards, run the whole step loop
  on chip, and exchange spike batches through the M5 boundary.

## 8. The SpiNNaker2 path for AARNN (low priority, never blocking)

### 8.1 What one neuron costs (ESTIMATES, to be measured in P2a)

**Resident state per neuron** in SoA f64, kernel fields only:

- dynamic state: about 128 B;
- parameters: about 360 B;
- spike ring: hist_len bytes;
- delayed input ring: 3 receptors × max delay × 8 B.

That is about 0.5–1 KB per neuron. Synapses live in DRAM rows fetched by DMA
on spike arrival, at about 16–28 B each (f64 weight, pre id, birth step,
delay, attenuation).

**Compute per neuron per 1 ms step,** with f64 in software on the M4F:

| Item | Count (shared-brain profile) | Cycle cost | Subtotal |
|---|---|---|---|
| Soma, filter, dendrite, threshold, traces | about 100 f64 operations | about 50–100 cycles each | 5–10 k cycles |
| Mg block | 1 software `exp` | about 2–4 k cycles | 2–4 k cycles |
| Synaptic events | 2,260 synapses × 5 Hz × 1 ms ≈ 11 events | about 300–400 cycles each | about 4 k cycles |
| STDP on post spikes | amortised | | 4–9 k cycles |

The 5 Hz mean rate is an ASSUMPTION. The total is about 15–25 k cycles at
that rate, or about 10–30 k across rates and plasticity loads.

### 8.2 Fit at full f64 biology (real time, 1 ms step)

| Unit | AARNN neurons (ESTIMATE) | Vendor LIF figure | Bound by |
|---|---|---|---|
| PE at 300 MHz (300 k cycles/step) | 10–30 | about 1,000 | soft-float f64 compute |
| PE by DTCM (96 KB less stack, buffers and runtime; about 60 KB for neurons) | about 60–120 | | memory (binds below real time) |
| Chip (152 PEs, 2 GB DRAM) | 1.5–4.5 k | > 150 k | compute |
| 48-chip board | 70–220 k | about 7 M | compute |
| Braunfels-size system (1,152 chips) | 1.7–5 M | 175 M | compute |
| JUBIS-size system (about 4,320 chips) | 6–20 M | | compute |
| TU Dresden system (about 35 k chips) | 50–160 M | | compute |

Checks:

- **DRAM bandwidth.** About 1.2 GB/s per chip at 4.5 k neurons (roughly
  double with STDP write-back), against 6.4 GB/s raw.
- **Router.** Keys per source PE keep the 16 K entries sufficient.
- **Graded cells.** A graded cell's f64 membrane value fits the 128-bit
  multicast payload.

Two levers trade precision for density, roughly 5–10× each: hardware f32,
and the exp/log accelerator. Neither is proposed without the owner (Q4).
Running below real time raises neurons per PE until DTCM binds (Q5).

### 8.3 What stays off-chip

- **Growth.** Neurogenesis, pruning, morphology and topology transactions.
  The host plans them; the board receives rows, routes and neurons in
  reserved slots. SpiNNaker's structural-plasticity precedent covers rewiring
  within preallocated rows only
  ([Bogdan et al. 2018](https://www.frontiersin.org/articles/10.3389/fnins.2018.00434/text)).
- **Brain-wide state:** neuromodulator globals and brain-wide reductions.
- **Durability:** snapshots, central backup, checkpoints.
- **Interfaces:** sensory and motor I/O, Gail, the orchestrator.
- **Dense bookkeeping.**

### 8.4 Kokkos route or native route?

- **Kokkos expresses bulk data-parallel kernels launched by a host thread.**
  It has no concept of multicast events, timer-driven loops or
  packet-triggered handlers, and those are AARNN's spiking communication.
  Sandia's stated focus (numerical simulation codes) suggests bulk solvers.
- **The native route runs the whole step loop on the PEs:** timer tick,
  packet handler and DMA row fetch, as SpiNNaker applications do.
- **Verdict: native, written in Rust where possible** (section 8.5), at the
  shard seam.

### 8.5 What a PE binary needs, and whether Rust `no_std` can meet it

What a PE binary needs, from the public device runtime
[snn-core](https://gitlab.com/spinnaker2/snn-core) (Apache-2.0, updated
14 December 2026):

| Requirement | What the vendor build does |
|---|---|
| Toolchain and ABI | `arm-none-eabi-gcc` with `-mcpu=cortex-m4 -mfpu=fpv4-sp-d16 -mfloat-abi=hard -mthumb`, `-std=gnu99`, `-O2`, function and data sections, `-static -nostartfiles -Wl,--gc-sections` (`cmake/chip_compile_flags.cmake`, `cmake/toolchains/arm-none-eabi.cmake`). |
| Memory layout | `Runtime/device/kernels/cmake/qpe.ld`: `ENTRY(Reset_Handler)`. ITCM at 0x0, 32 KB: `.isr_vector`, `.text`, `.rodata`, init arrays. DTCM at 0x8000, 96 KB: `.data`, `.bss`, a 4 KB heap/stack block at 0x1F000, and fixed `ERROR_LOG_ADDRESS` and `DATA_SPECS_ADDRESS` regions. An assertion fails the link if `.bss` reaches the error log. |
| Start-up and vectors | `-nostartfiles`. `Reset_Handler` and the vector table come from the vendor's prebuilt libraries (`firmware/lib/prebuilt/libSARK2_lib.a`, `libcommon_lib.a`, `libdrivers_lib.a`); only their headers are public. Applications define CMSIS-style handlers: `Timer_Int1_Handler`, `FT_INT_0/1_Handler`, `Comms_ml_Handler` (packets), and `DMA_ReadCallback`/`DMA_WriteCallback` (`snn_sys_isr.c`). |
| Event and packet API (C) | `mc_pkt_send(key, payload, size)`, `mc_rtr_write(entry, key, mask, route)` (router entries are writable from a PE at run time), `local_dma_transfer[_it]`, `dram_read[_it]`/`dram_write[_it]`, timers and interrupts (SARK2 headers). |
| Output | ELF, then a `.mem` image plus a `.map` (`cmake/create_executable.cmake`), loaded per PE by the host tool chain. |
| Host side | py-spinnaker2 (Python) builds and loads device code and writes parameter regions. The chip paper describes a C++ UDP host library, whose public source was not located. |
| SNN model plug-in | Soma models implement C functions such as `neuron_model_state_update(exc, inh, neuron, params)` with `REAL` = `float` inputs. The built-in Izhikevich uses f32 with a coefficient of 0.040008544921875. Synapse rows default to 4-bit weights, 3-bit delays (8 slots) and an 8-bit target index (macros allow wider, including `REAL` weights). |

Can Rust meet this?

- **ABI: yes.** `thumbv7em-none-eabihf` is a Tier 2 `no_std` target. With
  `-C target-cpu=cortex-m4` it uses the single-precision FPU and the
  hard-float AAPCS, which is what the vendor flags select. A Rust
  `staticlib` can therefore be linked by the vendor's CMake build with
  `qpe.ld` and the prebuilt libraries.
- **Two integration shapes:**
  - **(A) Thin C shell + Rust.**
    - The vendor's C `main`, interrupt handlers and data-specification glue
      stay. They call `extern "C"` Rust functions for everything AARNN:
      soma, synapse-row processing, delays, STP, STDP and routing updates.
    - C is limited to unavoidable glue: tens to low hundreds of lines.
    - **Recommended first.**
  - **(B) Rust application + FFI to SARK2.**
    - Rust defines the handlers (`#[no_mangle] extern "C" fn
      Timer_Int1_Handler()`) and calls `mc_pkt_send`, DMA and timers through
      `bindgen` bindings of the SARK2 headers. It still links the vendor's
      `Reset_Handler` and vector table.
    - Choose it if the shell keeps growing.
- **The vendor SNN pipeline cannot be reused as is.** Its synapse rows and
  `REAL` = `float` inputs cannot carry AARNN's f64 weights, delays beyond
  8 slots, STP, stochastic release or graded payloads. The Rust side
  therefore replaces the synapse-row format and spike processing. It does not
  just plug in a soma model. That is the bulk of the PE work.

Risks, stated plainly:

| Risk | Detail | Mitigation |
|---|---|---|
| 32 KB code budget | Soft-float f64 builtins, `libm::exp`, the kernel core, synapse processing, plus the vendor runtime must all fit in ITCM. The full AARNN kernel set may not. | Size-optimised builds without `core::fmt`. A CI size report from P2a. Split kernels across PEs (pipeline) if needed. Growth code never goes on-chip. |
| Closed prebuilt libraries | `Reset_Handler`, the vectors and SARK2 internals ship only as `.a` files. Whether handlers are weak symbols, how interrupt priorities are set, and toolchain-version coupling are unknown until linked. | Shape (A) first. Link tests in CI from P2b. Pin the snn-core revision. |
| Duplicate soft-float symbols | Rust's `compiler_builtins` and libgcc both define `__aeabi_d*`. | Both are IEEE-exact, so whichever binds gives the same results. Check link order and that no symbol is defined twice. |
| No PE emulator | QEMU (`mps2-an386`, Cortex-M4) runs the kernel core but not the SARK2 peripherals (router, DMA, timers). | Test kernels in QEMU. Peripheral code is tested only on hardware (optional P2c). |
| Python host loader | The loading path is py-spinnaker2 or SpiNNMan2 (Python). | Q9: accept a Python bridge, or wrap the vendor C++ host library (when located) from a Rust worker. |
| Online reconfiguration under growth | Growth is always on, so rows, routes and neurons change continuously. `mc_rtr_write` makes on-chip route changes possible. DRAM rows need reserved capacity. | Measure latency in P2c (optional). Design reserved slots in P2b. |
| Interrupt-safe Rust | Handlers share state with the main loop. | Critical sections (masking interrupts) and volatile access. No `static mut` without them. |

### 8.6 Development without hardware

- **P2a.** Build the kernel core for `thumbv7em-none-eabihf`. Run the
  equivalence vectors under QEMU (`qemu-system-arm -M mps2-an386 -cpu
  cortex-m4`).
- **P2b.** Link a reference PE image against the public snn-core and its
  prebuilt libraries, using `qpe.ld`. Use `--print-memory-usage` to check
  the ITCM and DTCM budgets.
- Neither needs a board. Cycle counts on a real Cortex-M4F development board
  are optional (Q8). Without one, QEMU instruction counts give an
  approximation that is not cycle-accurate.

## 9. Elsewhere in the estate

| Service | Verdict | Reason |
|---|---|---|
| AARNN (`aarnn_rust`) | **Rust-native path** (kernel core, Rayon, SIMD); Kokkos not adopted (section 5.4) | Data-parallel f64 kernels over SoA state. |
| AMES / FPAA search | Not appropriate | Many small independent circuit simulations, already parallel across candidates (Rayon, Slurm). |
| Gail | Not appropriate | LLM routing and trading bridge. Numeric work runs in libtorch (`tch`) and llama.cpp/Ollama with their own CUDA paths. |
| nmstt | Not appropriate | whisper.cpp through `whisper-rs`, with its own CPU, SIMD and CUDA backends. |
| Tracey | Not appropriate | Event-driven, latency-bound telemetry and governance. |
| Conductor, Refiner, Customers, Billing, nmchain | Not appropriate | I/O-bound control plane, web, identity and ledger. |
| NMC (C++) | Not appropriate as a compute user | Fleet operations. It may later advertise a node's accelerator capabilities for placement (specification line 313). |
| Webots physics work | Not appropriate | ODE-based solver. Distributing physics is a decomposition and transport problem. |
| Legacy `aarnn/` crate | Not appropriate | Legacy, f32 WGSL, superseded. |

## 10. Provisioning (swarmhpc)

- **Hosts need nothing new.** The Rust-native path ships in the existing
  per-arch `.deb` packages built by `build-and-release.yml` on self-hosted
  runners and installed by the `aarnn_native_node` role.
- **Optional role variables,** added only if P0/P1 introduce run-time knobs:
  a backend selector (default unchanged) and Rayon thresholds, rendered into
  `aarnn-node.env.j2`. Roll out under the quiet-restart policy.
- **For P2a/P2b, one self-hosted CI runner** (not production hosts) needs:
  - `rustup target add thumbv7em-none-eabihf`;
  - `qemu-system-arm`;
  - `arm-none-eabi-gcc` for the vendor link test.

  The job is label-triggered and stays off X64 Verify.
- **No Kokkos, Spack or CUDA package variants.** Appendix A keeps the Kokkos
  provisioning design in case Kokkos is revived.

## 11. Recommendation

1. **Kokkos is not adopted.** The owner closed it on 15 December ("drop
   kokkos"); the reopening conditions of section 5.4 stay on record.
2. **Build `crates/aarnn-kernel-core`** (`no_std`, Rust) as the single source
   of AARNN's per-element kernels for host and SpiNNaker2. Start with P0.
3. **Order the scaling levers by expected gain:**
   1. the algorithmic and state work already planned (M1, M2, M4, M5,
      D-SW-003);
   2. node kernels (Rayon over SoA, SIMD);
   3. GPU only where GPU time exists;
   4. SpiNNaker2 as an optional, low-priority track that never blocks the
      others.
4. **Port the post-M2 sparse forms,** never the dense O(H²) loops.

## 12. Phased plan

Phases P0, P1 and P3 do not depend on P2, and no phase depends on SpiNNaker2
hardware access.

### P0: kernel core and one kernel (Rust only)

- **Kernel:** `izh_transition` (hidden and output Izhikevich/AARNN soma
  update), with `lif_transition`.
- **Why this kernel:**
  - It runs in every AARNN network.
  - It is already pure.
  - It uses only f64 multiply/add, comparisons, clamps and `ceil`: no
    transcendentals, reductions or randomness. So it is bit-exact across
    every target with no digest change. It is the first certified
    deterministic kernel (specification 8.3).
  - It forces the parameter-layout question.
  - The synaptic accumulation matters more for time, but its layout is about
    to change (M2).
- **Work:**
  1. Create `crates/aarnn-kernel-core` (`no_std`, `libm` for `ceil`).
  2. Move `izh_transition`/`lif_transition` into it, re-exported from
     `neuron_kernels.rs`.
  3. Add a `ParamCache` (SoA per-neuron parameters, invalidated by the
     topology generation), which removes the per-step `from_preset`
     allocation.
  4. Run the Rayon path over SoA chunks.
  5. Add an optional stable-SIMD arm behind a cargo feature.
- **Equivalence tests:**
  - Compare `to_bits()` of every output field over at least 10⁸ random
    transitions, plus curated edge cases:
    - non-finite state and current;
    - sanitise resets;
    - refractory-blocked crossings;
    - threshold clamps;
    - every preset;
    - dt values giving 1, 2 and 64 sub-steps.
  - Run on x86_64 and aarch64 natively, and on `thumbv7em-none-eabihf`
    under QEMU. Vectors are generated once, and results are compared bitwise.
  - `runner_step_bench` digests before and after the move must be equal:
    - at least 200 steps on a small network with growth and pruning events;
    - 50 steps on a read-only copy of a shared-brain snapshot.
- **Concurrency check.** Two networks step concurrently in one process
  while a third loads. Step times must not degrade beyond shared-core
  contention.
- **Benchmark** (`examples/kernel_core_bench.rs`):
  - Arms:
    - (a) the current production path (AoS plus `from_preset`);
    - (b) serial over SoA;
    - (c) Rayon over SoA;
    - (d) SIMD over SoA.
  - Sizes: 10³ to 10⁶ neurons.
  - Thread counts: 1 up to all cores.
  - Report: median and p95 per call, ns per neuron, efficiency, and dispatch
    overhead.
  - Hosts:
    - the laptop (i9-9880H);
    - one cpu-x host (Falkor, 46 cores; binaries copied in, short capped runs
      within the host budget and Gail priority);
    - one gpu-x host (Xeon, CPU only).
- **Acceptance:**
  - 0 bit mismatches on all three targets;
  - equal digests;
  - no step-time regression in production configurations;
  - the Rayon threshold recommendations are written up.
- **Stop or redirect:** if the M4F soft-float results ever differ, stop the
  SpiNNaker2 track until the cause is understood. The host gains stand on
  their own.

### P1: wider kernels (after M2 compact state; D-SW-003 informs the sparse form)

1. Switch the host to `libm` transcendentals (Q2 = a, decided) as a
   versioned numerical-profile change, then move the synaptic filter, Mg
   block and active dendrite into the kernel core.
2. STP and the release hash.
3. CSR synaptic accumulation with delays, attenuation and STP scale,
   bit-exact through preserved row order, with prefix-sum `ReleasedEvent`
   compaction.
4. STDP/triplet proposals into command buffers.
5. Gap-junction coupling with a sorted cell list.
6. Row and column scaling and Dale passes.

Each step gets P0's treatment (bitwise or declared-tolerance tests, digest
runs, benchmark arms).

GPU work is parked unless Q3 frees GPU time. If it does, measure the
existing OpenCL/NVRTC mirrors first, and evaluate Rust GPU compilation of the
kernel core only if one of the NVIDIA Rust tracks has matured by then.

### P2: SpiNNaker2 (optional, low priority, never blocking)

- **P2a (no hardware).**
  - Build the kernel core for `thumbv7em-none-eabihf` (`cortex-m4`).
  - Run QEMU bit-exactness for every kernel-core function.
  - Produce code-size reports against 32 KB.
  - Publish a measured version of section 8.1/8.2 (QEMU instruction counts;
    board cycle counts only if Q8 is approved).
- **P2b (no hardware).**
  - Build a reference PE image in shape (A): vendor C shell plus Rust
    `staticlib`, linked with `qpe.ld` and the pinned snn-core prebuilt
    libraries.
  - Check the memory-usage report and symbol-clash checks.
  - Specify the AARNN synapse-row format, delay ring, reserved growth
    capacity and multicast key scheme.
  - Write a shard-seam adapter design (spike batches over M5 to the board's
    UDP link), including the host loader choice (Q9).
- **P2c (only if access materialises).**
  - Run one AARNN layer on a chip or board.
  - Compare spike trains and digests with the host reference.
  - Measure growth reconfiguration latency.
  - Re-check Sandia's Kokkos backend status (section 5.4).

### P3: provisioning

- Hosts need no changes (section 10).
- Add CI-runner prerequisites when P2a starts.
- Add role variables only if P0/P1 add run-time knobs.

### Cost and benefit per phase

| Phase | Cost (ESTIMATE) | Benefit | Gate |
|---|---|---|---|
| P0 | About 1 engineer-week. A label-triggered cross-target CI job. Short capped benchmark runs on one cpu-x and one gpu-x host | Kernel core in place. The per-neuron allocation is removed. Rayon tuned from data. Cross-target bit-exactness proven. No C++, no new pools | Acceptance above |
| P1 | About 4–6 weeks after M2 | The kernel core covers the step's per-element biology. CPU gains measured, not promised. Exact digests extended to transcendental kernels (Q2 = a) | Measured gain; digests equal |
| P2a | About 1 week (+ optional board, Q8) | Measured M4F fit and code size; first evidence for or against the SpiNNaker2 track | None; low priority |
| P2b | About 2–3 weeks | A linked PE image and a concrete adapter design, all without hardware | P2a passes |
| P2c | About 2–3 months; access cost | A third scaling substrate, at roughly 3 k AARNN neurons per chip at full biology (ESTIMATE) | Owner chooses to seek access |
| P3 | About 1–2 days | CI-runner prerequisites; optional role knobs | As needed |

## 13. Risks

| Risk | Mitigation |
|---|---|
| **R1. Drift between the Rust core and the OpenCL/CUDA C mirrors.** | The existing start-up gate, plus the bitwise vectors from P0 reused for the mirrors. |
| **R2. libm digest change (Q2 = a, decided).** | A versioned numerical-profile change at a safe boundary, announced, with before and after digests archived. |
| **R3. SIMD lane-mask errors.** | Bitwise tests including early-exit lanes. SIMD stays an opt-in arm until it passes. |
| **R4. SpiNNaker2 risks.** | See section 8.5: code budget, closed libraries, symbol clashes, no emulator, Python loader, growth reconfiguration, interrupt safety. |
| **R5. Watching items do not mature** (Sandia's Kokkos backend; NVIDIA's Rust GPU tracks). | Nothing depends on them. |

## 14. Open questions for the owner

Answered and removed on 15 December:

- **C++ in the engine.** "Prefer rust throughout where possible": the kernel
  core is Rust and Kokkos is not adopted.
- **Seeking SpiNNaker2 access.** Optional and low priority. Phases are
  arranged so that nothing blocks on it.
- **Q10, Kokkos.** "drop kokkos": closed as not adopted. Appendix A and the
  reopening conditions of section 5.4 stay on record.
- **Q2, transcendentals.** "use exp for bit-exact results everywhere": option
  (a). The pure-Rust `libm` `exp`/`ln` run on every target, host included.
  The one-time host digest change ships as a versioned numerical-profile
  change at a safe boundary, with before and after digests archived (R2).

Still open:

1. **Q1. Source of the SpiNNaker2 claim.** What was the source for
   "SpiNNaker2 is now supported by Kokkos"? Only Sandia's in-progress backend
   was found (section 3.1).
2. **Q3. GPU time for AARNN.** Can gpu-a/gpu-b (RTX 3060) or llm-host give AARNN
   any GPU time without displacing Gail's model layers? If not, GPU work stays
   parked. What is llm-host's GPU model?
3. **Q4. f64 on SpiNNaker2.** Keep software f64 on the M4F (exact, about
   10–30 neurons per PE)? Or allow hardware f32 and the exp accelerator
   (about 5–10× denser, a precision change)? The default is f64.
4. **Q5. Real time on SpiNNaker2.** Is slower-than-real-time operation
   acceptable there? It trades speed for neurons per PE until DTCM binds.
5. **Q6. P0 benchmark hosts.** Which cpu-x host and which gpu-x host may run the
   short P0 benchmarks, and when?
6. **Q7. Ordering.** Should P1 wait for M2 compact state, as recommended?
7. **Q8. Optional board purchase.** Is a small Cortex-M4F development board
   approved for real cycle counts in P2a? Without it, QEMU instruction counts
   are used.
8. **Q9. Host loader.** If the SpiNNaker2 track proceeds, is a Python bridge
   (py-spinnaker2 or SpiNNMan2) acceptable on the host side of a board
   "worker"? Or must the host side be Rust, using the vendor's C++ UDP
   library through FFI once it is located?

## 15. Sources

Kokkos:

- Project, blog, releases and CHANGELOG: <https://kokkos.org>,
  <https://kokkos.org/blog/>, <https://github.com/kokkos/kokkos/releases>,
  <https://github.com/kokkos/kokkos/blob/develop/CHANGELOG.md>
- Requirements: <https://kokkos.org/kokkos-core-wiki/get-started/requirements.html>
- Architecture options: <https://github.com/kokkos/kokkos/blob/develop/cmake/kokkos_arch.cmake>
- `partition_space`: <https://kokkos.org/kokkos-core-wiki/API/core/spaces/partition_space.html>
- Kokkos Kernels and Tools: <https://github.com/kokkos/kokkos-kernels>,
  <https://github.com/kokkos/kokkos-tools>
- Ubuntu packages: <https://packages.ubuntu.com/search?keywords=kokkos&searchon=names&suite=all&section=all>

Kokkos and neuromorphic hardware:

- KUG 2026 report: <https://kokkos.org/blog/2026-03-kug-report/>
- KUG 2026 programme: <https://kokkos.org/blog/kug-2026-program-announced/>
- The talk: <https://youtu.be/YESNZBW57SA>
- Memory Space Instances discussion: <https://github.com/kokkos/kokkos/issues/9195>
- Sandia: <https://www.sandia.gov/news/publications/hpc-annual-reports/article/advancing-neuromorphic-computing-at-the-neural-exploration-and-research-lab/>

SpiNNaker2:

- Chip paper: <https://arxiv.org/abs/2607.24396>
- System paper: <https://arxiv.org/abs/2401.04491>
- TU Dresden overview: <https://tu-dresden.de/ing/elektrotechnik/iee/hpsn/spinnaker2/at-a-glance>
- py-spinnaker2: <https://spinnaker2.gitlab.io/py-spinnaker2/index.html>,
  <https://zenodo.org/records/21776585>
- snn-core, a public mirror of the device runtime: <https://gitlab.com/spinnaker2/snn-core>
  (`cmake/chip_compile_flags.cmake`, `cmake/toolchains/arm-none-eabi.cmake`,
  `cmake/create_executable.cmake`, `Runtime/device/kernels/cmake/qpe.ld`,
  `Runtime/device/api/lib/spiking/snn_lib/snn_sys_isr.c`,
  `Runtime/device/firmware/include/SARK2/`,
  `Runtime/device/kernels/spiking_neuron_models/izhikevich/`)
- JUBIS and Sparxity:
  <https://www.supercomputing.news/emerging/sparxity-spinncloud-julich-jubis-spinnaker2>,
  <https://www.datacenterdynamics.com/en/news/spinncloud-rebrands-to-sparxity-announces-cluster-deployment-at-j%C3%BClich-center-in-germany/>
- Access (mailing list): <https://groups.google.com/g/spinnakerusers/c/FrU4ybq0LDg>
- Structural plasticity on SpiNNaker: <https://www.frontiersin.org/articles/10.3389/fnins.2018.00434/text>

Rust:

- Platform support (`thumbv7em-none-eabihf`, `nvptx64-nvidia-cuda`):
  <https://doc.rust-lang.org/nightly/rustc/platform-support.html>,
  <https://doc.rust-lang.org/nightly/rustc/platform-support/thumbv7em-none-eabi.html>
- `libm`: <https://docs.rs/libm/latest/libm/>,
  <https://github.com/rust-lang/compiler-builtins/tree/main/libm>
- `std::simd` tracking issue: <https://github.com/rust-lang/rust/issues/86656>
- wgpu `Features::SHADER_F64`: <https://docs.rs/wgpu/latest/wgpu/struct.Features.html>
- NVIDIA CUDA Rust (cuda-oxide, cutile-rs):
  <https://developer.nvidia.com/blog/introducing-cuda-rust-two-tracks-for-writing-gpu-kernels/>
- Krokkos: <https://events.academiccloud.de/event/143/contributions/511/>,
  <https://zenodo.org/records/18846952>

Repository:

- Kernels: `src/neuron_kernels.rs`, `src/aarnn/dynamics.rs`,
  `src/aarnn/plasticity.rs`
- Runner: `src/runner.rs` (`update_izh_layer_cpu`,
  `run_legacy_biological_kernel`)
- Device paths: `src/cl_compute.rs`, `src/gpu_api.rs`
- Benchmark: `examples/runner_step_bench.rs`
- Toolchain: `rust-toolchain.toml`
- Specification: `docs/specifications/distributed-whole-brain-emulator-v1.1.md`
  (8.3, 8.5, 9.4, line 806)
- Plans: `docs/execplans/rpi5-cluster-viability.md`,
  `docs/execplans/biomimetic-drosophila.md`
- swarmhpc: `swarmhpc/ansible/roles/aarnn_native_node`,
  `group_vars/sm_amd64.yml`

## Appendix A. The evaluated Kokkos design (not adopted; kept for a reopening)

If a reopening condition in section 5.4 is met, the first-version design
applies.

**Crate and build**

- A crate `crates/aarnn-kokkos-sys` behind a cargo feature `kokkos`, off by
  default.
- An `extern "C"` C++ shim over pointer and length arguments, preferred to
  `cxx` or Krokkos.
- `build.rs` either uses an installed Kokkos (`KOKKOS_ROOT`) or builds a
  SHA-256-pinned vendored release with the `cmake` crate. That build is
  static, position-independent and C++20, with
  `-ffp-contract=off -fno-fast-math` and generic `ARMV80`/x86-64
  architecture flags.
- It links `kokkoscore`, `gomp` and `stdc++`, after checking the binary for a
  `libomp`/`libgomp` clash.

**Data and dispatch**

- Zero-copy unmanaged host Views over Rust slices.
- The same generation-stamped SoA, CSR and ring caches as section 4.2.
- On CUDA, device-resident state, and `--fmad=false` for certified kernels.

**Threads**

- Kokkos' OpenMP pool joins the single concurrency budget, with one pinning
  owner.
- No nesting inside Rayon or tokio.
- Kokkos' process-wide OpenMP instance would make networks contend. A
  try-lock falls back to Rust, which is safe only for bit-exact kernels.
  `partition_space` (experimental) would be evaluated for per-network
  instances.

**P0 and provisioning**

- P0 would port `izh_transition` with a bitwise start-up gate, a 10⁸-vector
  test, digest runs and a Kokkos-against-Rayon benchmark on the same three
  hosts.
- Provisioning:
  - static vendored Kokkos (OpenMP) inside the existing `.deb`, needing only
    `libgomp1`;
  - an `aarnn-rust-cuda` package variant (`Kokkos_ARCH_AMPERE86`, static
    cudart) only with GPU time;
  - no Spack on hosts;
  - no runtime dependency on Ubuntu's `libkokkos-dev`;
  - `LICENSES/LLVM-exception.txt` plus REUSE annotations.
