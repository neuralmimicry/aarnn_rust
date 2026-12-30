# Establish the baseline and safety net

This ExecPlan is a living document maintained under `.agent/PLANS.md`. It implements Phase 0 of `docs/specifications/distributed-whole-brain-emulator-v1.1.md` without changing runtime semantics.

## Purpose and observable outcome

Create a reproducible description of what the repository builds and does before the distributed architecture changes. At completion, a developer or Codex session can reproduce supported standalone and seven-node behaviour, including burst-to-persistent gRPC fallback, and can run an authoritative CI command set. Current behaviour is captured honestly: a baseline may document redundant layer computation or cross-node incoherence, but must not certify it as correct.

## Specification authority and traceability

- Primary sections: 1, 2, 19, 20.1, 21.1, 21.14, 22 and Appendix D.
- All `INV-001`–`INV-017` are future safety constraints; Phase 0 records current compliance/gaps without implementing them.
- Phase gate: supported builds/tests pass, baseline artefacts are reproducible and runtime semantics are unchanged.
- Required architecture decisions: logical time, synaptic event boundary, numerical profiles, durability and control-plane fencing.

## Prerequisites and phase boundary

There is no implementation-phase prerequisite. Work on a dedicated branch or worktree and preserve existing dirty changes. Phase 0 may add tests, fixtures, documentation, deterministic instrumentation and CI configuration, but must not alter biological transitions, distributed assignment, transport semantics, persistence compatibility or UI behaviour except to expose existing behaviour diagnostically.

## Scope

- Inventory workspace crates/packages, entry points, feature flags, generated artefacts, protocols, environment variables, deployment scripts and test suites.
- Resolve canonical paths corresponding to every candidate file in Section 19.1.
- Capture supported standalone and seven-node scenarios with deterministic input fixtures, state/event snapshots and resource/transport metrics.
- Reproduce the observed small-network layer-sharding fallback and 120 ms burst timeout/persistent gRPC fallback where the current code still contains them.
- Establish formatting, lint, unit, integration, web/browser, protocol/schema, security, licence and documentation checks.
- Create ADRs under `docs/architecture/decisions/` for the five locked design areas.

## Non-goals

- Do not fix layer sharding, logical time, transport reliability or failover yet.
- Do not introduce new IDs, schemas, executor paths or production feature flags.
- Do not rewrite modules merely to make the inventory cleaner.
- Do not treat nondeterministic current results as golden scientific truth; record variability and provenance.

## Repository orientation

Before implementation, replace this initial orientation with verified repository-relative paths. Locate manifests and canonical implementations for `distributed.rs`, `runner.rs`, `network.rs`, `topology.rs`, `transmission.rs`, `aer.rs`, `bridge.rs`, `dynamics.rs`, `morphology.rs`, `transport.rs`, `ui.rs` and the web files. Locate any USB/libusb/rusb, serial, AER hardware bridge, hot-plug and device-permission code, including whether it blocks a UI/runtime thread or bypasses causal admission. Locate `.proto`/OpenAPI sources, generated outputs, container/deployment definitions, CI workflows, existing golden data and runtime configuration.

Record the exact supported toolchains and commands rather than assuming a single Cargo workspace or JavaScript package manager. Identify how seven nodes are launched in CI or a controlled test environment and which hardware-dependent checks require a labelled runner.

## Architecture and safety constraints

Baseline instrumentation must be observational. Use stable fixture-local identifiers and canonical serialisation only for test artefacts; do not leak provisional formats into production APIs. Redact credentials, tokens and sensitive neural/peripheral payloads. Bound logs and captures by size and duration.

If a USB AER device or fixture is available, capture its descriptor/protocol version, endpoint modes, timestamp source, sequence/overflow behaviour, maximum measured event rate, hot-plug/reconnect behaviour and coexistence with existing workstation A/V/HID. Store no unredacted serial number or raw sensitive payload in ordinary logs. Where hardware is unavailable, create a deterministic USB AER emulator/fault fixture without claiming physical-device validation.

Golden artefacts must include code revision, configuration digest, seed/input digest, toolchain/platform, node topology and the exact command. If repeated current runs differ, preserve each result or an accepted variability envelope and mark the scenario nondeterministic.

## Milestones

### Milestone 0.1 — Repository and workflow inventory

Map workspace packages, binaries, services, protocols, generated sources, configuration precedence, deployments and test commands. Produce a concise repository architecture note and update this plan with canonical paths. The milestone is proven when a clean checkout can follow the recorded commands through dependency preparation, build and existing tests without undocumented manual steps.

### Milestone 0.2 — Reproducible current-behaviour fixtures

Add deterministic inputs and bounded capture tooling for at least one standalone brain and the current seven-node three-layer deployment. Capture layer assignments, emitted/received spike batches, transport selection/fallback, state snapshots/digests and resource metrics. Run each scenario repeatedly and document stability or variance. No assertion may describe current cross-node execution as causally correct unless independently proved.

### Milestone 0.3 — CI safety net

Encode the discovered formatting, lint, unit, integration, web, browser, schema, security, dependency/licence and documentation commands in CI with appropriate fast and scheduled tiers. Hardware, multi-node, chaos and performance jobs may use labelled/nightly runners but must produce durable evidence and explicit skip reasons when infrastructure is unavailable.

### Milestone 0.4 — Architecture decisions

Create ADRs for superdense logical time, precise event-stage ownership, per-variable numerical profiles/deterministic reference mode, active/warm/immutable-checkpoint durability and quorum lease/fencing. Each ADR records context, decision, alternatives, consequences and compatibility/migration effect, and cites the normative specification sections.

### Milestone 0.5 — Baseline gate

Repeat the supported scenarios from a clean environment, compare artefacts, inspect the diff for accidental runtime changes and record the accepted baseline version. The result becomes the reference used by later phases for behavioural comparison, without freezing known defects as required semantics.

## Progress

- [x] `2026-09-29 18:46Z` Verified the test-contract correction in Unified CI
  run `36579172049`: both Verify jobs, Release Metadata, Wiki sync and all four
  Linux package jobs succeeded, including the X64 integration tests and Phase 0
  fixture. The separate `Publish Release` job failed at
  `Create or update GitHub release` because `gh` was not installed on gpu-a
  (`gh: command not found`, exit 127). `ssh <user>@192.0.2.66` confirmed
  Ubuntu 26.04 and `apt-cache policy gh` reported an Ubuntu Universe candidate
  (`2.46.0-4`); the runner currently has no `gh` executable. The workflow
  already supplies `GH_TOKEN` to its `gh release` calls, so this failure is a
  missing CLI prerequisite rather than token rejection.
- [~] `2026-09-29 18:46Z` Add an idempotent GitHub CLI installation/authentication
  preflight to `.github/workflows/build-and-release.yml`'s `publish-release`
  job before artifact download, then verify the updated release job in Actions.
- [x] `2026-09-29 18:50Z` `git diff --check` and
  `go run github.com/rhysd/actionlint/cmd/actionlint@v1.7.7 -shellcheck=off
  .github/workflows/build-and-release.yml` pass. The workflow check reports no
  YAML, expression or action errors; the new shell preflight is clean. Default
  actionlint also surfaces existing ShellCheck warnings at lines 498 and 764,
  outside the changed step.
- [~] `2026-09-29 18:50Z` Commit and push the workflow fix to `main`; confirm a
  fresh Actions run passes `Publish Release` using the preflight-installed CLI.

- [x] `2026-09-29 13:56Z` Diagnosed the X64 gate in Actions run
  `36569004274` (job `109407994726`): gpu-a now acquires and completes the job;
  formatting, lint, build and library/browser tests pass, but the all-features
  integration step fails only
  `connectome_display_contract_is_exposed_across_supported_ui_sources` at
  `tests/web_ui_browser_compat.rs:304`. The iOS view correctly chooses
  `.syntheticColumns` through `views.snapshot`, while the source-contract test
  recognised only wire-name, upper-camel enum and display-label spellings.
  Updated the test to recognise Swift's lower-camel property spelling and
  assert that the iOS view selects both shared snapshots. This changes no
  runtime or specification semantics. `cargo test --locked --all-features
  --test web_ui_browser_compat` passes all 14 tests;
  `cargo fmt --all --check` and `git diff --check` pass.
- [~] `2026-09-29 13:57Z` Commit and push the test-only correction to `main`, then
  verify a fresh Unified CI run completes the X64 integration gate and the
  remaining queued jobs.

- [x] `2026-08-23 12:00Z` Recorded the workspace, manifests, canonical Rust,
  protobuf, UI, persistence and deployment paths with `cargo metadata`, source
  inspection and `rg`; the active cross-review records the dirty-worktree
  boundary.
- [x] `2026-08-23 12:00Z` Captured a reproducible standalone reference digest;
  `cargo test --locked --test phase0_baseline` and the corresponding unit test
  passed.
- [x] `2026-08-23 12:00Z` Replayed the seven-node compatibility fixture;
  `distributed::tests::phase0_seven_node_capture_matches_current_compatibility_behaviour`
  passed in the workspace suite.
- [!] `2026-08-23 12:00Z` Fast/scheduled multi-node, browser, security and
  documentation CI tiers plus the five ADRs are not present in this workspace.
  The Phase 0 gate is therefore not complete; these require repository CI and
  review ownership.
- [x] `2026-09-24 06:25Z` Assessed `.github/workflows/build-and-release.yml`
  and reproduced the linked X64 failure with
  `NM_DISABLE_OPENCL=1 cargo test --locked --all-features --lib --bin web_ui`:
  428 tests passed and the three growth/runner failures were isolated to
  biological admission being added after empty execution layers were created.
- [x] `2026-09-24 06:25Z` Repaired growth publication ordering in `src/runner.rs`:
  biological admission now completes before a new execution layer or dense
  state is materialised, and biological ID vectors are resized only after the
  admission boundary. The AARNN early-cell maturation boundary uses a bounded
  `f32` tolerance. Growth fixtures now use admitted coordinates and assert
  successful ownership publication.
- [x] `2026-09-24 06:25Z` Added the ARM-only
  `runner::tests::` unit-suite step to the workflow, quoted the selector so the
  workflow remains valid YAML, and verified the equivalent local command passed
  74 tests. The complete X64 library/web gate passed 431 library tests and 16
  web UI tests.
- [x] `2026-09-24 07:20Z` Audited the morphology brief against canonical paths:
  legacy procedural morphology is `src/morphology.rs`, growth and route caches
  are in `src/runner.rs`, stable distributed generations/routes are in
  `src/topology_model.rs`, persistence is in `src/runtime.rs`, and the Rust/web
  views are `src/ui.rs` and `web_ui/app.js`. Existing Phase 0, morphology, UI
  topology and phase 2–8 safety tests passed before the additive morphology
  contract work.
- [x] `2026-09-25 14:40Z` Inspected the GitHub Actions X64 job from run
  `36147657145` (job `108112738377`). The all-features integration command
  already ran `tests/phase0_baseline.rs` successfully; the later dedicated
  fixture command omitted `--all-features` and failed compiling seven calls to
  the OpenCL-gated `Runner::log_gpu_cpu_fallback`. `NM_DISABLE_OPENCL=1` only
  disables runtime device use. Aligned the dedicated fixture command with the
  all-features profile. Ruby YAML parsing and `git diff --check` passed; the
  changed workflow command is `.github/workflows/build-and-release.yml:303`.
- [x] `2026-09-28 05:53Z` Inspected Webots container run `36332404746`:
  `docker/setup-qemu-action@v3` fails on runner `gpu-a` because no `docker`
  executable exists. GitHub runner inventory confirms an online Linux ARM64
  runner (`cpu-b-aarnn-rust`); the failed run confirms the Linux X64 lane. The
  workflow currently publishes amd64+arm64 under immutable `sha-*` and
  `latest` tags using Docker Buildx. Replace that path with native Podman builds
  for both architectures, followed by a Podman manifest publish and Skopeo
  platform verification. A local Podman probe is currently unusable because
  its binary cannot load `libgpgme.so.11`; CI setup must test executable
  availability and install usable system packages rather than test only PATH.
- [~] `2026-09-28 05:53Z` Updating `.github/workflows/webots-container.yml` to
  remove Docker/QEMU/Buildx dependencies while preserving published image
  names, immutable SHA reference, `latest` alias, build arguments and OCI
  metadata; then validate workflow YAML, shell syntax and the diff.
- [x] `2026-09-28 05:53Z` Reworked Webots publication into native Podman
  amd64/arm64 builds and a GHCR manifest job. Manual dispatches build both
  architectures without registry login or push; main-branch runs retain the
  immutable `sha-*` and `latest` publication behavior. `actionlint`, Ruby YAML
  parsing, `bash -n`, ShellCheck for both matrix expansions and `git diff
  --check` passed. The local Podman executable cannot load `libgpgme.so.11`, so
  runtime builds are verified on the actual self-hosted runners.
- [x] `2026-09-28 05:59Z` Ran workflow dispatch `36384153953` on the X64 and
  ARM64 self-hosted runners. The native X64 image build passed. ARM64 exposed a
  Containerfile Docker BuildKit heredoc that Podman's parser treated as
  Dockerfile instructions (`Unknown instruction: IMPORT`). Updated the build
  step to equivalent `python -c` syntax; no GHCR authentication or push ran.
- [x] `2026-09-28 06:02Z` Re-ran manual dispatch `36384360838`; native amd64
  (X64, 41 seconds) and arm64 (ARM64, 1 minute 25 seconds) image builds both
  passed, including the Containerfile transformation and architecture checks.
  Authentication, GHCR pushes and manifest publication were skipped as
  intended for this branch dispatch.
- [ ] `2026-09-28 06:02Z` Merge the tested change and validate the main-branch
  manifest assembly, Skopeo platform checks, immutable SHA tag and `latest`
  publication.
- [x] `2026-09-29 10:57Z` Merged the local Podman branch into `main` as
  `fd57e3a`. `cargo metadata --no-deps --format-version 1` confirmed the
  workspace packages; `git merge-tree --write-tree main
  codex/fix-webots-container-podman-20260928` identified one conflict at
  `webots_world/worlds/multi_neuroworld.wbt`. Kept the incoming habitat and both
  C. elegans instances. `git diff --cached --check` passed before commit. Pushed
  `main` to `origin` and removed the eight local codex branches and five remote
  codex heads. The self-hosted-runner commit was patch-equivalent to a commit
  already in `main`; the other branch tips were ancestors after the merge. Local
  build/test suites were not run for this branch-cleanup task. Cross-product
  acceptance and the Phase 0 gate remain open.

## Validation and acceptance

- A clean checkout executes every documented supported build/test command.
- The same fixture records its code/config/input/toolchain provenance and produces reproducible artefacts or an explicitly quantified nondeterministic envelope.
- The seven-node evidence includes node/layer assignments and transport fallback rather than relying on log anecdotes.
- CI fails on formatting, lint, test, stale generated schema/client, documentation-link or unsafe-code-policy violations according to the recorded policy.
- `git diff` and behavioural comparisons show no intentional runtime semantic change.
- Documentation examples used by the baseline are exercised where practical.

## Rollout, compatibility and rollback

This phase adds observation, tests and documentation only. Any instrumentation capable of affecting timing must be disabled by default or use bounded asynchronous export, and its measured overhead must be reported. Rollback removes the instrumentation/CI wiring without changing saved brain state or protocols. Baseline artefacts remain immutable and versioned for comparison.

## Risks and mitigations

- Current concurrency may prevent bitwise repeatability. Preserve inputs and event traces, quantify variance and avoid false golden assertions.
- Seven-node hardware may not be present in ordinary CI. Provide a deterministic process-level topology and a labelled real-cluster job.
- Generated outputs may be mistaken for sources. Record generators and add stale-output checks.
- Diagnostic logging may perturb the 120 ms fallback. Measure overhead and provide lower-volume counters/event sampling.

## Surprises & Discoveries

The repository is a single primary Rust package with an exporter dependency;
the generated protobuf Rust module is build-time output rather than a checked-in
file. Native mobile projects, browser automation and multi-process acceptance
infrastructure are absent and are carried forward as explicit blockers.

The linked CI regression was caused by a growth transaction crossing the
biological ownership boundary after `ensure_layer_exists` had already created
an empty layer. Moving admission before dense topology mutation exposed compact
fixtures that requested out-of-membrane positions; those fixtures now provide
valid in-area positions. YAML parsing also exposed that the ARM test selector
must be quoted because its trailing `:` is syntax-sensitive.

The 2026-09-25 X64 workflow failure is a command-profile mismatch: the
all-features integration suite completed `phase0_baseline`, but the subsequent
dedicated invocation omitted `--all-features`. This disabled the compile-time
OpenCL helper required by current `Runner` call sites; the OpenCL environment
switch controls runtime device selection only.

The 2026-09-27 Webots image workflow failure is a container-tool mismatch:
Docker QEMU setup runs before any build step, but the self-hosted runner is
Podman-based and has no Docker executable. Native X64 and ARM64 runners are
available, so there is no need to add QEMU or a Docker-compatible daemon.
The first native multi-architecture check then found a second compatibility
issue: Podman does not accept the Docker BuildKit heredoc `RUN` block in the
Webots Containerfile. Its equivalent bytecode-compilation/removal operation is
now expressed as a Python `-c` command; both native architectures must pass
before publication.

The 2026-09-29 Unified CI X64 job reached integration tests after the gpu-a
runner recovered. Its only failure was a source-contract assertion that omitted
Swift's lower-camel `syntheticColumns` spelling. The iOS view already selected
the shared synthetic and anatomical snapshots; the test now checks those
bindings directly rather than treating a naming-style difference as a missing
display mode.

## Decision Log

- Initial decision: Phase 0 is observational and must not repair known distributed defects. Authority: Section 20.1.
- Initial decision: unstable current outputs are evidence, not normative golden biology. Authority: Sections 1 and 21.1.
- `2026-09-24` Growth admission remains the transaction boundary. Empty layers
  are never materialised after a rejected biological decision; tests that need
  compact multilayer growth use explicit admitted coordinates. Authority:
  `INV-014` and the biological ownership transaction introduced in the current
  implementation.
- `2026-09-24` ARM verification must run the growth/runner unit suite even
  though it omits the heavier duplicate X64 library, integration, doctest and
  release-smoke gates. The workflow uses the quoted Cargo test selector and
  disables OpenCL for deterministic CPU validation.
- `2026-09-28` Webots container publication will build natively with Podman on
  Linux X64 and ARM64 self-hosted runners, publish architecture-qualified
  staging tags, then assemble the existing immutable SHA and `latest` aliases
  with a multi-architecture manifest. This preserves native page-size and
  image behavior without Docker, Buildx or QEMU. Authority: Phase 0 CI safety
  net and repository requirement to keep Linux Actions jobs on self-hosted
  runners.
- `2026-09-28` Keep the Webots Containerfile build step compatible with Podman
  by avoiding BuildKit-only heredoc syntax while preserving the bytecode-only
  package transformation.
- `2026-09-29` Preserve the iOS display contract and extend the cross-product
  source test to recognise its existing lower-camel Swift property spelling;
  explicitly assert the iOS view selects both shared display snapshots.
  Authority: Phase 0's CI safety net and unchanged cross-product display
  contract.

## Outcomes & Retrospective

Host baseline and compatibility evidence are recorded. Reproducibility is
limited to the available host/reference fixtures; heterogeneous target,
browser/device and distributed CI evidence remains open and is carried into
the later phase gates.
