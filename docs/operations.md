# Operations

## Training

Run a local training pass:

```bash
scripts/train.sh
```

The output model artefact is written to `ml/models/demo_model.json`.

## Serving

Start the local API:

```bash
python -m uvicorn ml.inference.server:app --host 0.0.0.0 --port 8000
```

Health check:

```bash
curl http://127.0.0.1:8000/healthz
```

Prediction:

```bash
curl -X POST http://127.0.0.1:8000/predict \
  -H 'content-type: application/json' \
  -d '{"inputs":[0.1,0.2,0.3]}'
```

## Deployment

Apply the desired overlay:

```bash
scripts/deploy.sh canary
scripts/deploy.sh prod
```

## Runtime diagnostics and log retention

The native `aarnn_rust` binary writes timestamped session logs under `logs/` by
default. Use `--no-log` (alias `-q` or `--quiet`) to suppress AARNN console/file
diagnostics and timing metrics when profiling for maximum throughput:

```bash
cargo run --all-features --bin aarnn_rust -- --ui --no-log
```

Normal logs keep UI rendering separate from neural compute. `[ui.graphics]`
records the renderer actually selected, WGPU adapter/backend/driver/API details
or Glow GL strings, plus WGPU device-loss and surface errors. `[compute.cuda]`
records CUDA driver/runtime versions, device UUID, context/kernel/synchronization
errors, and the process-lifetime cached GPU-count probe. `[compute.backend]`
records rate-limited transitions to CPU reference execution. Panic entries
include a forced backtrace. SIGHUP, SIGTERM and Ctrl-C are logged as graceful
shutdown requests, followed by a final log flush.

Session files rotate at 20 MiB by default, retaining up to five rotated files.
For default `logs/nm-<timestamp>.log` files, old sessions are pruned to at most
10 sessions and 512 MiB total. Log entries are capped at 32 KiB. Available disk
space is checked during writes (at least every five seconds); a warning is
emitted below 2 GiB free, and the AARNN file sink flushes and disables itself
below 512 MiB free. The warning/critical lines include structured
`disk_pressure` and `action` fields for systemd/journald, node exporters, or
other automated log monitors. The process preserves that free-space reserve
instead of allowing its own log writer to consume it.

Tune bounded retention and disk thresholds with these environment variables;
invalid or out-of-range values fall back to the defaults or are clamped:

| Variable | Default | Meaning |
| --- | ---: | --- |
| `NM_LOG_ROTATE_BYTES` | `20971520` | Maximum bytes per active/rotated file (64 KiB–1 GiB). |
| `NM_LOG_ROTATE_COUNT` | `5` | Rotated files per session (1–20). |
| `NM_LOG_ROTATE_SESSIONS` | `10` | Retained timestamped sessions (1–100). |
| `NM_LOG_TOTAL_BYTES` | `536870912` | Aggregate timestamped log history budget (8 MiB–4 GiB). |
| `NM_LOG_DISK_WARN_FREE_BYTES` | `2147483648` | Emit a disk-pressure warning at or below this free-space level. |
| `NM_LOG_DISK_STOP_FREE_BYTES` | `536870912` | Flush and disable the file sink at or below this free-space reserve. |
| `NM_LOG_AER_FRAMES` | `0` | `1` logs every consumed AER sensory frame (`[debug] consumed AER sensory frame network=...`). By default a worker logs each network's first frame and then one `consumed AER sensory frames` summary per 10 s, because the line is written under the network lock on every step. |

Example for a constrained workstation:

```bash
NM_LOG_ROTATE_BYTES=10485760 NM_LOG_ROTATE_COUNT=3 \
NM_LOG_ROTATE_SESSIONS=5 NM_LOG_TOTAL_BYTES=134217728 \
NM_LOG_DISK_WARN_FREE_BYTES=1073741824 \
NM_LOG_DISK_STOP_FREE_BYTES=268435456 \
target/debug/aarnn_rust --ui
```

## GPU sharing: nm-gpu

`nm-gpu` (crate `crates/nm-gpu`, installed by the aarnn-rust package and also
released as its own `nm-gpu-<version>-<platform>.tar.gz`) decides whether a GPU
is spare for a purpose without taking VRAM that Gail's llama.cpp servers hold
or will need. AARNN, Webots, dphys and the other simulators ask it before
using a GPU.

```bash
nm-gpu status                                  # GPUs, users, Gail, leases, spare MiB
nm-gpu lease --purpose webots --need-mib 1024 --pid "$PID"   # exit 0/3/4
nm-gpu unlease --purpose webots --pid "$PID"
nm-gpu release-request                         # ask every holder to give its GPU back
nm-gpu decide --purpose webots --need-mib 1024 # advisory: would it be spare now?
```

Launchers use `lease`: it decides and records the reservation under the
arbiter lock, exits 0 and prints `vendor=nvidia device=<index> uuid=<uuid>`
when a GPU is spare, exits 3 and prints `reason=<why>` when none is, and exits
4 when the host has no GPU (a host without the NVIDIA driver answers at once
without running anything). The pid must be running and the caller's (any pid
for root). `decide` takes no lock and records nothing, so two launchers that
both `decide` would be handed the same VRAM; use it for status checks and for
a holder re-checking its own GPU (`--holder-pid`). `unlease` without `--pid`
drops every lease the caller holds for that purpose.

Detection reads `/proc/driver/nvidia/gpus/*` and runs `nvidia-smi` queries
bounded by a timeout (`NM_GPU_SMI_TIMEOUT_MS`, default 5000); it keeps no NVML
handle. A GPU is spare only when Gail's resident VRAM, Gail's reservation,
other leases and a margin (`margin_mib`, default 1024) still leave the
requested MiB free. Gail's reservation is `gail_reserve_mib` plus whichever is
larger, its floor or the peak it held in the last `gail_memory_secs` (900),
minus what it holds now. Only that 900 s peak is remembered, in `/run`, so it
is gone after a reboot or a long rotation; the floor is what protects Gail
when a simulator starts before llama-server (after a reboot, during a
rotation, while the failover watchdog has Gail on the CPU, while a server
loads). **The floor is required.** A detected GPU is not spare until
`gail_floor_mib` is set, including when the policy file is missing (reason
`gail_floor_mib not configured; set 0 explicitly on hosts without Gail`). Set
it to the VRAM Gail's largest model needs on every GPU host that runs Gail
(gpu-a, gpu-b, llm-host) and to an explicit `0` on GPU hosts without Gail; the
swarmhpc role writes it. A floor of `0` on a GPU where Gail runs or ran in
the last `gail_memory_secs` makes it not spare (`gail_floor_mib is 0 but
Gail runs on this GPU; set its model size`), so a template default such as
`{{ floor | default(0) }}` cannot satisfy the requirement unnoticed. A host may instead give a floor per GPU in
`gail_floor_mib_by_gpu`, keyed by UUID or index: once that table has an entry
the global floor is not used, every detected GPU needs its own entry, and a
key that matches no detected GPU (a mistyped UUID) makes nothing spare.
Leases count per pid: a pid's leases reserve what it has not allocated yet,
and a holder re-checking its GPU is credited only VRAM it leased for that
purpose, never VRAM it took without a lease. MiB figures read from the shared
directory are capped at the GPU's size.

A GPU is also not spare when its mean utilisation is above `max_util_pct`
(default 80); when a llama-server (any `llama-server*` program, PR builds
included) may resize itself at its next start (`--fit`, or `-ngl`/`--ctx-size`
left to llama.cpp's default fit, including `-ngl -1`, `-ngl auto` and `-c 0`)
or ollama runs on it (it sizes its layers to the VRAM free when it reloads a
model), unless `allow_with_fit = true`; when more than `max_unaccounted_mib`
(1024) of used VRAM belongs to no process nvidia-smi lists (an owner in
another namespace may be Gail's); and for `release_hold_secs` (600) after a
release request for it, unless Gail holds its full reservation again first,
so VRAM freed for a rotation is not handed to the next lease. llama.cpp's
`LLAMA_ARG_FIT`, `LLAMA_ARG_N_GPU_LAYERS` and `LLAMA_ARG_CTX_SIZE` count too
when the server's environment is readable (the same user, or root); otherwise
only its command line is known. `--query-compute-apps` leaves out graphics
processes (Xorg, a Webots or other OpenGL window), so when compute processes
leave more than `max_unaccounted_mib` unexplained nm-gpu also reads
`nvidia-smi -q -x` and counts the graphics processes it lists; one whose
memory the driver reports as N/A stays unexplained, so that GPU fails safe.
The report is parsed as strict XML: output that is not well-formed (a
process name with an unescaped `<` or `&`, a truncated report), a field
repeated within a process or GPU, an element inside a field, or a process
or GPU listed twice leaves the graphics processes unknown, and the GPU stays
blocked. Because a name that closes its own entry can still add well-formed
fake ones, the whole report is also rejected when a listed process has `<`
or `>` in its name or command line, or its command line cannot be read.
A compute process nm-gpu cannot identify (no
pid or no process name from nvidia-smi, and no readable proc entry) counts as
a resizing server. llama-server and ollama processes are always Gail's; so is
any process whose name or command line contains an entry of
`gail_process_match`. A holder's own VRAM counts as available to it only for
the caller's own processes (any for root) and never for Gail's. Inside a
container nothing is spare: nvidia-smi reports host pids, which cannot be
matched with the container's, so decide on the host and pass the GPU in
(`NM_GPU_CONTAINER=0` declares a `--pid=host` container). podman, docker,
systemd-nspawn, LXC and Kubernetes (k3s/containerd) containers are
recognised, as is any overlay root filesystem. A container on another root
filesystem with a private cgroup namespace (`0::/`), its own `/proc` and no
marker is not: there the unaccounted-VRAM check protects Gail only while
Gail's servers are resident, so run simulators that ask nm-gpu on the host or
in a recognised container. The policy file is `/etc/neuralmimicry/nm-gpu.toml`
(example in `/usr/share/doc/aarnn-rust/nm-gpu.toml.example`); it must be
readable by the programs that ask, because an unreadable or invalid file makes
nothing spare. `NM_GPU_CONFIG`, `NM_GPU_RUN_DIR`, `NM_GPU_PROC_ROOT`,
`NM_GPU_NVIDIA_SMI` and `NM_GPU_CONTAINER` replace a policy input (test
fixtures, and the container declaration above); whenever one is set, nm-gpu
names it once on stderr and in `nm-gpu status`, so a value a service
inherited cannot change the policy unnoticed.

Leases and release requests live in `/run/nm-gpu` (mode 1777, created with a
root-owned 0644 `arbiter.lock` by `/usr/lib/tmpfiles.d/nm-gpu.conf`; the
tarball ships `nm-gpu.tmpfiles.conf` without installing it: copy it to
`/etc/tmpfiles.d/nm-gpu.conf` and run `systemd-tmpfiles --create`). A
directory that is missing and cannot be created, cannot be read, or where
Gail's VRAM cannot be recorded makes nothing spare. A lease records its pid's
start time and counts only while that process runs, so a reused pid does not
inherit it. The directory is writable by everyone, so a file counts only when
it is a regular file owned by the uid in its name (opened without following
links, at most 1 MiB), and an ordinary user's lease only while its pid is
that user's (root's may name any pid). A lease written by an older nm-gpu has
no start time: it still reserves while its pid runs, but its pid is never
signalled. When another user has planted a file under the caller's name,
which the caller cannot remove from the sticky directory, the caller writes
an alternate `<prefix>-<uid>.<random><suffix>` instead, trusted on the same
terms. Services run with `ProtectSystem=strict` need
`ReadWritePaths=/run/nm-gpu`, or their leases and Gail records fail and
nothing is spare. Holders poll the request files (each
user's requests of the last 10 minutes are kept, so a second request does not
hide the first); holders that leased with `--notify signal` also receive
SIGUSR2, only on a pid the lease's owner may claim and never on a process
that is or may be Gail's. Timestamps more than a minute in the future are
ignored. A caller waits at most 10 s for the arbiter lock, then fails instead
of hanging; `release-request` takes no lock, so Gail's model rotation can run
`nm-gpu release-request` before it loads a model without waiting behind a
lease.

### AARNN on a shared GPU

On a host with an NVIDIA GPU an AARNN process asks nm-gpu (purpose `aarnn`)
before it touches the GPU; when the GPU is not spare it runs on the CPU. The
lease asks for the device contexts the probe opens (`NM_GPU_AARNN_CONTEXT_MIB`,
default 640: a CUDA and an OpenCL context) plus an estimate of the device
buffers of every network that follows the global manager, and grows at the
next poll when the networks grow (the GPU is given back if it is not spare for
the grown need). `NM_GPU_AARNN_NEED_MIB` fixes the need instead.

The accelerator starts (the latency probe, the gate below and the lease) on a
background thread at the first step of a network that follows it; no step
waits for it, and the networks step on the CPU until it is ready (up to about
a minute). A spiking-simulator run that starts before then stays on the CPU.

A background thread gives the GPU back when nm-gpu no longer finds it spare or
a release request names `aarnn` (polled every `NM_GPU_AARNN_POLL_SECS`, default
5), and takes it again after `NM_GPU_AARNN_REACQUIRE_CHECKS` (6) spare checks
and at least `NM_GPU_AARNN_MIN_CPU_SECS` (120) on the CPU. A reacquire that
fails (no usable manager, or a release request during the probe) waits twice
as long each time, up to `NM_GPU_AARNN_RETRY_CAP_SECS` (3600). Giving the GPU
back is immediate for new work; the lease itself is removed only once every
holder has dropped the old manager, because its contexts and buffers take VRAM
until then. Runners drop it at their next step boundary, and every loop that
can keep a runner without stepping it drops it at the top of each pass, never
waiting for a lock (the distributed node loop, held or paced included; the
UI's sim thread; the workspace scheduler, per network; once a second for a
runner stepped through the C interface (`nm_step`), such as a paused Webots or
MuJoCo controller); the spiking simulator drops it at its next step. Device
buffers are freed before the manager, so the lease never returns before the
VRAM is free, and the context is torn down off the step thread (also when a
runner is dropped). A holder that is slow to
drop it is logged every minute (`[compute.lease] draining=1`). GA evaluations
never use the GPU on such a host: their launches would share the main
networks' queue and kernel locks and stall them, and an evaluation can run
for minutes. If the lease thread cannot start or panics, the GPU is given back
the same way and the process stays on the CPU.

A lease that cannot be taken or recorded (a busy arbiter lock, or no usable
`/run/nm-gpu`, as on a host without the package's tmpfiles entry) means the
CPU. So does a GPU host whose `/etc/neuralmimicry/nm-gpu.toml` does not set
Gail's floor (`gail_floor_mib`, an explicit `0` where Gail does not run): the
`[compute.lease]` line then gives the reason `gail_floor_mib not configured`.
A floor of `0` on a GPU where Gail runs keeps AARNN on the CPU too
(`gail_floor_mib is 0 but Gail runs on this GPU`). So does a host with NVIDIA
device nodes (`/dev/nvidiactl`, `/dev/nvidiaN`) whose GPUs nm-gpu cannot see
(no `/proc/driver/nvidia/gpus`, as in a container without the driver's proc
tree), WSL2 (whose GPU is `/dev/dxg`), and a host with more than one NVIDIA
GPU. A device that does not
certify the whole core pipeline (below) is not worth the VRAM: its context
and lease are released. An `NM_GPU_*` hook inherited by the AARNN process is
named once on its stderr. `NM_GPU_LEASE=0` turns arbitration off: the GPU is
then used without a lease (plain device selection).

Every device runs a bit-exact gate at start-up: a kernel is used only when its
check ran and its results equal the CPU's bit for bit (NaN and the sign of
zero aside); a kernel without a check is never certified. The checks compare
with the runner's own CPU functions over IEEE edge cases (NaN, infinities,
signed zeros, subnormals, extremes) and many values: every Izhikevich preset
at several time steps, every plasticity rule and clamp form, homeostasis and
growth eligibility. The
`[compute.gate]` log line lists the certified kernels per backend; the core
pipeline (neuron step, accumulation, filter, STP, plasticity) runs on the
device only when all of it is certified. Plasticity still takes the CPU
reference for a network the kernel cannot reproduce (a plastic-cell mask,
graded activity, its own matrix rule or clamp, a layer shard), and a matrix
whose launch fails falls back to that same reference. The device input stages
(dense and morphology accumulation into the first hidden layer, learning of
`w_in`) feed layer 0: a network whose sensory input targets another layer (the
Human profile with two or more hidden layers feeds layer 1) gets its input and
its `w_in` learning on the CPU, as the reference does. Accumulation over
morphology synapses (the sparse routes into every hidden layer and the output)
always runs on the CPU: those device routes scale each synapse by the current
short-term-plasticity release instead of the release of the frame its delay
reads, filter layer 0's synaptic current without its drives, give layer-0 cells
without a sensory route no input and sum in another order, so they stay off
until a bitwise test over real delayed synapses certifies them. The slow
maintenance pass (synaptic scaling, Dale) and the structural Dale pass mark the
device weight copies stale, so device learning continues from the maintained
matrices. AARNN hidden-layer
accumulation without morphology always runs on the CPU: the dense device route has no term for the recurrent
currents or layer 0's theta, perceptual-error and random-energy drives. So
does its output accumulation without morphology, which reads the last hidden
layer's spikes of this step through the delay history. The dense device sums
of LIF and Izhikevich networks upload the presynaptic spikes the reference
reads from host state before each sum: the step-start spikes for backward
sums and for the forward and output sums of the reference's parallel
branches, this step's spikes on its sequential branches. The
device synaptic filter takes the static acetylcholine gain; the dynamic ACh
level is applied on the host after either filter, as on the CPU. A neuron
step leaves the adaptive threshold and the refractory counter as they were
while their branch is off. A network whose cells
have different biology (a per-cell type profile) runs its AARNN transition
stages (neuron step, accumulation, STP) on the CPU. A shard that stores only
its own matrix rows, or whose matrices do not match its populations, never
takes the device (nor starts it). Release decisions use
the neuromodulated release probability, built after the neuromodulator update
as on the CPU. Neuromodulation and morphology energy always run on the CPU. The backend that won the start-up latency probe
is remembered in `~/.cache/aarnn/gpu-probe-*.json` (`NM_GPU_PROBE_CACHE=0`
turns that off); the gate still runs every time.

A device stage that cannot run falls back to the CPU and logs
`transition=CPU_reference_fallback stage=...` (the first 8, then at powers of
two). Stages skipped by design while a device serves the core pipeline (the
cases above) count as fallbacks too, so the counts show every stage that does
not reach the device. `NM_COMPUTE_FALLBACK_LOG_ALL=1` logs every one, so a per-stage tally
shows which stages never reach the device.

## Step cost: dense passes and slow maintenance

`Runner::step` touches every dense weight matrix in a few places: long-term
plasticity, the rate homeostat (every 10 ms), row-sum synaptic scaling, the
Dale pass and the connection-presence counters. They are scheduled as follows.

- **Layer ownership.** A layer shard (`layer_range` set by the distributed
  worker) learns, scales, enforces Dale and counts presence only in matrices
  whose rows are cells it computes: `w_in` and the recurrent and backward
  matrices of layer `l` belong to `l`, forward matrix `l` to `l + 1`, `w_out`
  to the output stage. A warm backup layer is not processed. An unsliced
  runner (single node, web UI) owns every matrix.
- **Row parallelism.** Every dense pass runs one matrix row at a time on the
  Rayon pool when the matrix has at least `NM_SIM_PAR_MATRIX_COLD`/`_HOT`
  cells. A row is always processed by the same sequential code, so results do
  not depend on thread count or scheduling.
- **Slow maintenance.** Synaptic scaling and the Dale pass are slow homeostatic
  processes. They run every `NM_SLOW_MAINTENANCE_INTERVAL_MS` of simulated time
  (default 5 ms; 5 steps at `dt` = 1 ms) as the closed form of that many
  per-step passes, so their effect per second is unchanged: scaling multiplies
  each row by the product of the per-step factors (a row that grows into the
  `w_max` cap is scaled step by step), and a Dale blend with strictness at
  least 0.5 (every shipped profile) is complete after one pass. Scaling on the
  shipped profiles has a ~50 ms time constant; longer intervals are cheaper
  but measurably change rates (on a 1200-cell test network the low-rate layer
  fired ~18 % faster at 10 ms and ~43 % faster at 20 ms; 5 ms stayed within
  run-to-run spread).
  Learning and the rate homeostat stay on their own per-step cadences. A value
  at or below `dt` restores the per-step schedule exactly; signed plasticity
  bounds (`w_min < 0`) always use it.
- **Dale at the point of change.** Between passes only sign-preserving rules
  change weights. Synapses written by structural rules get Dale's principle
  where they are written (the I/O and L2/3 to L4 floors) or in a Dale pass at
  the end of the step (growth, pruning, morphology results, resizes), so no
  step reads a wrong-signed synapse.
- **Connection presence** is credited lazily per row and stays exact: at the
  end of a step that changed structure, for the rows a floor or a maintenance
  pass changed, and in full every 100 ms. Snapshots and the long-term
  connection count include the pending steps.

| Variable | Default | Meaning |
| --- | ---: | --- |
| `NM_SLOW_MAINTENANCE_INTERVAL_MS` | `5` | Simulated ms between synaptic-scaling/Dale passes. `0` (or anything at or below `dt`) runs them every step exactly as before. |
| `NM_SIM_PAR_MATRIX_COLD` / `NM_SIM_PAR_MATRIX_HOT` | `65536` / `4096` | Smallest matrix (rows x cols) that runs its dense passes on Rayon. |
| `NM_SIM_PAR_MAX_WORKERS`, `RAYON_NUM_THREADS` | all cores | Rayon parallelism of the step. |
| `NM_MORPHO_THREADS` | a quarter of the process's CPUs, at least 1 | The most threads one morphology evolution pass runs on, clamped to 1 up to the process's CPUs; also the most threads that idle pools kept for reuse may hold (past that, the smallest idle pool is dropped first). A background pass runs as a job of an evolution pool that no other pass uses while it runs. A synchronous pass of more than 4096 synapses and segments is installed into such a pool. A pass gets one thread per 4096 items, up to this cap. All passes running together have at most twice this cap of threads; a pass that would go past that gets one thread instead of waiting, so the total is exceeded by at most one thread per pass started while at the bound. A pass gives its threads back when it ends, panics included. The threads cover the process's CPU mask, read when the pool is built, and run at nice 10, so passes running together share whatever CPU the steps leave. A smaller synchronous pass runs on the stepping thread, as before. Evolve's parallel phases (grid energy, growth movement, spatial forces) used to share the step's Rayon pool, and every parallel section of a step queued behind them for minutes. Fewer threads make a growth pass slower, never skipped. The `morphology/evolve/background_pass` timing and the `background_applied`, `background_discarded` and `background_failed` (the pass panicked) counters show whether growth keeps up. Over a report, `background_pass` = applied + discarded + failed, apart from passes still running at its edges or whose network was dropped. |
| `NM_METRICS_REPORT_INTERVAL_MS` | `2000` | Window of the `[METRICS REPORT]` phase timings. |

`Runner::step/*` metrics break the step down by phase
(`learning`, `rate_homeostasis`, `weight_maintenance`, `structural_dale`,
`connection_presence`, `connection_presence_rows`, `structure_barrier`), and
the `structure_changed/*` counters say which structural rule forced an
end-of-step pass. To profile a snapshot offline:

```bash
cargo run --release --features growth3d,morpho --example runner_step_bench -- \
  --snapshot latest.snapshot.json --steps 200 --warmup 3 --state-out state.json
```

Two runs with the same arguments print the same `digest`; `--check-dale`
records the largest number of Dale violations seen after any step.

## Large networks: preload, load commands and launch health

Connectome-scale networks (the 20,048-neuron FAFB fly: a 693 MB compact or
2.7 GB pretty snapshot) stay on the workers. When a startup snapshot is larger
than 256 MiB and nodes preload it (`NM_PRELOAD_NODE_NETWORK`, on by default),
the orchestrator keeps only its configuration and sends a bare
`NetworkConfig` in `LoadNetwork`. Set `NM_DISTRIBUTE_STARTUP_SNAPSHOT=1` to
make the orchestrator hold and send the snapshot anyway.

**Configuration fingerprints.** A worker re-applies a `LoadNetwork` payload
only when its biology changed. The fingerprint (`ConfigFingerprint` in
`src/distributed.rs`) has three parts:

| Part | Hashes | Used for |
| --- | --- | --- |
| `raw` | the exact payload bytes | repeated commands: no decode at all |
| `config` | the `NetworkConfig` with deployment metadata reset (a snapshot's `net`) | bare-config payloads |
| `snapshot` | the whole decoded checkpoint with `net.deployment`, `t`, `t_ms`, `layer_range` and `runtime_state` reset | snapshot payloads |

The semantic parts serialise the typed values straight into a hasher, so no
second copy of the payload is built. A preloaded network records the same
three parts for the configuration that the orchestrator derives from the same
network and config files. The `snapshot` part is recorded only when the
orchestrator will send the snapshot. The orchestrator's first load is then
recognised as identical. A change in placement only (layers, warm backups,
depth, deployment modes) updates the worker's layer ranges and never
re-imports.

**Real changes.** The worker decodes the payload once, without holding the
network lock and without a lossy `String` copy. It then drops the payload
bytes and imports the decoded checkpoint in place, moving its matrices into
the runner. The peak is the old runner plus one decoded checkpoint. Before
this change, the worker held the payload, a `String` copy, two decodes and the
old runner at once, all under the write lock.

**Snapshot exports.** `GetNetworkSnapshot` copies the network under the read
lock and serialises the copy after releasing the lock. The worker runs at most
one full export at a time; further requests wait for it and can be cancelled
while they wait. Previously the step and time were read with a second full
decode, which the metadata pass now replaces.

**Memory admission.** The preload admission check compares the estimate with
`min(scope cap - scope usage, MemAvailable)`. It also logs
`[warn] memory-peak ...` when that headroom cannot hold the steady estimate
plus one runtime transient (`max(4 x payload, estimate / 2)`), such as a
re-import or a full export. `run_sim.sh` repeats those lines after the initial
loads.

**`run_sim.sh` launch health** (`scripts/run_sim_health.sh`):

- **Memory cap.** The launch scope's `MemoryMax` is 80 % of RAM, lowered to
  `MemAvailable - NM_MEMORY_HOST_RESERVE_MB` (default 2048) when the host has
  less available. A runaway is then killed inside the scope instead of by the
  global OOM killer. `NM_MEMORY_MAX` sets the cap explicitly, and
  `NM_MEMORY_GUARD=0` disables it.
- **Start acknowledgement.** After arming, the launcher waits at most
  `--start-ack-timeout` seconds (`NM_START_ACK_TIMEOUT`, default 300) for each
  worker to log `simulator network <id> armed (playing=true)`. On timeout it
  prints the workers' last log lines and the memory state, then shuts down.
- **Process exits.** While it waits for loads, the environment, Start and the
  run itself, the launcher watches:
  - every worker and the orchestrator, using the PID in each log's
    `[session] pid=` line (zombies and reused PIDs count as exited);
  - the TCP bridges;
  - the `run_webot.sh` runtime launcher;
  - the physics owner.

  When one exits, the launcher names the process and its PID and gives the
  likely cause. An OOM kill is recognised from the scope's `memory.events`
  `oom_kill` counter and the kernel log. The report also shows the last log
  lines without inventory chatter, then the launcher shuts down cleanly.

```text
run_sim.sh: ERROR: distributed worker 'drosophila_fafb_0' (pid 2615570) exited while waiting for its Start acknowledgement.
  likely cause: killed by the kernel OOM killer (scope memory.events oom_kill 0 -> 1)
  kernel: ... Out of memory: Killed process 2615570 (aarnn_rust) total-vm:63438108kB, anon-rss:31516568kB ...
  memory now: MemAvailable 30120 MB, scope usage 2210 MB, scope cap 28000 MB
  last lines of logs/sim_cluster_<pid>/webots_drosophila_fafb_0.log:
    ...
```

The helpers are tested without a brain runtime:
`python3 scripts/qa/test_run_sim_health.py`. The worker side is covered by
`cargo test --lib -- fingerprint preloaded network_snapshot_exports peak_check`.

The 29 Nov 2026 incident went as follows:

1. The FAFB worker preloaded its snapshot, but it recorded a hash of the raw
   file bytes, which a load command can never match.
2. The orchestrator's first `LoadNetwork` therefore counted as
   `[config changed]` and re-applied the configuration.
3. Meanwhile the orchestrator UI requested the full network snapshot every
   ~11 s with a 10 s timeout. Each request started an uncancellable
   ~150 s export under the network read lock, so the Start command queued
   behind the load and the exports.
4. The exports piled up until the worker reached 31.5 GB and the global OOM
   killer killed it. `run_sim.sh` kept retrying Start until Ctrl-C.

## Hybrid k3s and native AARNN nodes

Cluster membership is held by the orchestrator process. Run exactly one
orchestrator replica and make its gRPC address routable from native workers. For
k3s, Kubernetes service-link variables are detected automatically inside pods;
outside Kubernetes, configure workers explicitly:

```bash
NM_ORCHESTRATOR_ADDRS=http://192.0.2.61:50051
NM_ADVERTISE_ADDR=192.0.2.60:50051
NM_NODE_ID=native-cpu-a
NM_PRELOAD_NODE_NETWORK=0
```

`NM_ORCHESTRATOR_ADDRS` accepts comma-, semicolon-, or whitespace-separated
endpoints in preference order. Singular `NM_ORCHESTRATOR_ADDR` and the equivalent
`AARNN_*` names remain supported. Connection and RPC bounds can be adjusted with
`NM_ORCHESTRATOR_CONNECT_TIMEOUT_MS` and `NM_ORCHESTRATOR_RPC_TIMEOUT_MS`.
Set `NM_NODE_ID` (or `--node-id`) to a stable, host-unique value so reconnects
replace the same membership entry and UI node labels remain recognisable.

If every endpoint is unavailable, a worker listens for the orchestrator UDP
beacon on port 50050 and keeps retrying rather than exiting. Broadcast and
loopback discovery remain enabled; set `NM_DISCOVERY_TARGETS` on the orchestrator
to add unicast targets across k3s/LAN boundaries. Set `NM_ADVERTISE_ADDR` whenever
the gRPC bind address is wildcarded or NAT could otherwise make the registered
worker address ambiguous.

Distributed spike streams are peer-to-peer. Kubernetes engine pods must
therefore advertise addresses that native workers can route to as well; merely
making the orchestrator reachable is insufficient. The SwarmHPC deployment runs
engine pods on their node networks at TCP 50052, separate from the orchestrator
on TCP 50051.

The causal migration contracts are currently reference-only and default-off.
The generated causal service has a bounded validation/echo implementation for
contract testing, not a production shard receiver or durable acknowledgement
boundary.
Do not enable `causal_transport`, `replicated_durability`, `management_v1` or
`workstation_io` in a deployment until the corresponding generated protocol,
quorum, durable-store and browser/native-device gates have passed. Existing
layer/vector `SpikeBatch` traffic is compatibility behaviour and is not a
claim of causally coherent distributed execution.

Useful checks:

```bash
kubectl -n aarnn get deployment aarnn-orchestrator \
  -o jsonpath='{.spec.replicas}{"\n"}'
kubectl -n aarnn logs deployment/aarnn-orchestrator --tail=200

systemctl status aarnn-node
journalctl -u aarnn-node -n 100 --no-pager
ss -lntup | grep -E ':50050|:50051|:50052'
```

For authorised read-only workspace observation, the gateway also provides:

```text
GET /api/runtime/workspaces/{workspace_id}/topology?max_nodes=512&max_edges=4096
```

The response is bounded and carries `topology_generation`, layer/node metadata,
active state and exact non-zero weighted edges for the included nodes. It is a
local-runner compatibility projection until the distributed shard snapshot RPC
and generated management clients are accepted; it must not be treated as
cluster-global topology evidence.

The web UI and Rust UI connect to the orchestrator, not independently to every
worker. Their status/node selectors therefore include native nodes as soon as
those nodes join and disappear after stale membership is pruned.

Authenticated remote orchestrators accept a bearer token on every gRPC status,
snapshot, control, and AER request. Configure the web gateway with
`NM_ORCHESTRATOR_BEARER_TOKEN`; the Rust CLI accepts
`--orchestrator-bearer-token` or the same environment variable. The native Rust
UI exposes a password-style Bearer token field in **Remote Orchestrators** and
also reads `NM_UI_REMOTE_ORCHESTRATOR_BEARER_TOKEN`, or the token file named by
`NM_UI_REMOTE_ORCHESTRATOR_BEARER_TOKEN_FILE` (mode 600; keeps the token out of the
environment and the process list). Browser login remains the
gateway session login, while Android and iOS use the gateway's `/api/login`
session and never connect directly to port 50051.

To launch the native UI as a remote client, use `--ui-remote-only` with the
remote endpoint and token. It implies `--ui`; do not add `--orchestrator` or
`--node`, because those flags start a local distributed role and require a
separate local management principal and state configuration:

```bash
target/debug/aarnn_rust \
  --ui-remote-only \
  --orchestrator-addr='http://aarnn-orchestrator.neuralmimicry.ai:50051' \
  --orchestrator-bearer-token="$AARNN_ORCHESTRATOR_TOKEN"
```

From a source checkout, the equivalent command is:

```bash
cargo run --bin aarnn_rust --features ui -- \
  --ui-remote-only \
  --orchestrator-addr='http://aarnn-orchestrator.neuralmimicry.ai:50051' \
  --orchestrator-bearer-token="$AARNN_ORCHESTRATOR_TOKEN"
```

The desktop `ui` feature includes `growth3d`, which is required for displaying
the biological topology supplied by the remote network.

## Continuum Autoscaler + Tracey Recruit

When runtime autoscaling is enabled, AARNN sends a Tracey recruit block with every
`/node/recruit` request. This is required by Continuum environments that enforce
Tracey metadata.

Required runtime env:

```bash
NM_RUNTIME_CONTINUUM_URL
NM_RUNTIME_CONTINUUM_HOSTS
```

Tracey defaults (applied when not overridden):

```bash
NM_RUNTIME_CONTINUUM_TRACEY_AGENT_PREFIX=aarnn
NM_RUNTIME_CONTINUUM_TRACEY_AUTO_DISCOVERY=1
```

Optional Tracey override:

```bash
NM_RUNTIME_CONTINUUM_TRACEY_STATUS_ADDR=http://<host>:<port>
```

The autoscaler runs in its own task, so a slow or hung Continuum API never
stops hosted workspaces from stepping. Continuum provisions the host inside
the `/node/recruit` request, so one recruit call is bounded by
`NM_RUNTIME_CONTINUUM_RECRUIT_TIMEOUT_SECS` (default 900); connecting is
bounded by 10 s and the orchestrator telemetry read by 15 s.

Quick runtime verification:

```bash
curl -s -c /tmp/aarnn.cookies -H 'Content-Type: application/json' \
  -d '{"username":"<user>","password":"<pass>"}' \
  http://<aarnn-web-ui>/api/login >/dev/null

curl -s -b /tmp/aarnn.cookies http://<aarnn-web-ui>/api/runtime/status
```

Expect autoscaler fields to show:
- `"enabled": true`
- non-empty `"last_action"` with recruit success
- `"cluster_nodes"` > 1 after remote recruit

Telemetry warning interpretation:
- If `"cluster_nodes"` is already > 1 and workspace distribution shows multiple
  nodes, a `last_action` value like
  `"cluster telemetry unavailable: failed to connect to orchestrator for autoscaler telemetry"`
  can be stale from an earlier transient outage.
- On older images, restart `deployment/aarnn-web-ui` to clear that stale warning.
- Runtime code now clears this message automatically after telemetry recovers
  (`src/runtime.rs`, `clear_stale_cluster_telemetry_error`).

## Distributed gRPC authentication

The orchestrator and every node serve the `DistributedNeuromorphic` gRPC
service on `--grpc-addr`. It carries `Join`, `Heartbeat`, `UpdateNetwork`
(load, replace, start and stop networks), `RunGAEvaluation`, the snapshot
exports and the spike streams. `src/cluster_auth.rs` authenticates every call.
It picks one mode at startup and logs it:

| Mode | When | Who is served |
|---|---|---|
| Mutual TLS | `NM_GRPC_TLS_CERT`, `NM_GRPC_TLS_KEY` and `NM_GRPC_TLS_CA` are set (management and stable profiles) | Peers presenting a client certificate signed by the CA |
| Bearer not enforced (rollout) | The shared bearer below **and** `NM_INSECURE_TRUSTED_NETWORK=1` | Everyone; each caller and method that sends no valid bearer is logged once (`carried no valid cluster bearer`) |
| Shared bearer | `NM_ORCHESTRATOR_BEARER_TOKEN` is set (else `NM_MANAGEMENT_BEARER_TOKEN`) | Calls carrying `authorization: Bearer <token>`, from any host, loopback included |
| Insecure trusted network | `NM_INSECURE_TRUSTED_NETWORK=1` | Everyone (logged as a warning; isolated lab networks only) |
| Loopback only (default) | None of the above | Same-host callers (`127.0.0.0/8`, `::1`); remote calls get `UNAUTHENTICATED` |

The precedence is top to bottom. With the shared bearer, set the same value on
the orchestrator, every node and every web UI or client. Every client attaches
it whenever it is set, in every mode:
- Nodes attach it to `Join`, heartbeats, spikes (burst and persistent
  streams), sensory frames, GA forwarding and snapshot transfers.
- The web UI and control API, the CLI (`--orchestrator-bearer-token`, else
  the variables above), the runtime autoscaler and remote GA send it.
- The desktop UI sends the token typed into **Remote Orchestrators**, else
  `NM_UI_REMOTE_ORCHESTRATOR_BEARER_TOKEN`, else the file named by
  `NM_UI_REMOTE_ORCHESTRATOR_BEARER_TOKEN_FILE`.

`CausalDataPlane`, `StableShardDataPlane` and `StableCheckpointTransfer` share
the listener but are not wrapped; they are used by the live (mTLS) profile.

**Rolling upgrade.** Processes that predate this change send no bearer, so
enabling enforcement while any of them still runs cuts them off. Upgrade in
two phases:
1. Set the bearer **and** `NM_INSECURE_TRUSTED_NETWORK=1` everywhere, then
   roll out the new binaries. Nothing is refused. Each listener logs every
   caller and method that sent no valid bearer once.
2. When every process runs the new binaries and the listeners log no
   `carried no valid cluster bearer` warnings, remove
   `NM_INSECURE_TRUSTED_NETWORK` everywhere. The bearer is then enforced.

Single-host runs (`scripts/run_sim.sh`, the combo scripts, local `run_webot.sh`)
use loopback addresses and need no setting. `run_webot.sh`'s multi-host remote
mode sets `NM_INSECURE_TRUSTED_NETWORK=1` for the processes it starts.
`scripts/deploy_mixed_cluster.sh` creates an `aarnn-cluster-auth` Secret and
gives the bearer to the orchestrator, the nodes and the web UI.

**SwarmHPC (`continuum_tenant_aarnn`, `aarnn_native_node`).** The ordinary
profile (`continuum_tenant_aarnn_stable_migration_enable: false`) runs plaintext
gRPC between pods and LAN hosts. Without a credential an image with this change
refuses every worker and the web UI, so SwarmHPC wires one bearer everywhere
from the `nm-webots-sensory-ingress` Secret (`continuum_tenant_aarnn_cluster_bearer_*`
in `group_vars/all.yml`): `secretKeyRef` on the orchestrator, engines, web UI
and control API (with a `checksum/cluster-bearer` pod annotation so a rotation
restarts them), and a root-only `NM_ORCHESTRATOR_BEARER_TOKEN` line in each
native worker's `/etc/default/aarnn-node`. `continuum_tenant_aarnn_cluster_auth_enforce`
selects the phase: `false` (default) also sets `NM_INSECURE_TRUSTED_NETWORK=1`
everywhere (phase 1 above), `true` removes it (phase 2).
`-e continuum_tenant_aarnn_cluster_bearer_rotate=true` generates a new bearer
on the control host and patches the Secret; run the full site playbook after it
so the native workers get the new value.

The stable profile already uses mTLS, so it needs no change.

**Discovery.** Workers with a configured orchestrator (`--orchestrator-addr`,
`NM_ORCHESTRATOR_ADDRS`) behave as before: they accept only beacons naming one
of their endpoints. A worker with no configured orchestrator used to join
whichever host beaconed first. It now joins only an orchestrator whose signed
beacon verifies against its own bearer.

An orchestrator holding the bearer sends a signed beacon,
`NEUROMORPHIC_ORCHESTRATOR_SIGNED:v1:<unix secs>:<hmac-sha256>:<addr>`,
alongside the legacy one, which older workers still read. Signed beacons must
name a concrete address, so set `NM_ADVERTISE_ADDR`. They are rejected more
than 300 s from the receiver's clock. `NM_DISCOVERY_ACCEPT_UNLISTED=1` admits
any beacon. `NM_INSECURE_TRUSTED_NETWORK=1` lets a worker with no configured
orchestrator accept unsigned beacons again; it never widens a configured
endpoint list, so the rollout flag cannot move a production worker to a
private test orchestrator on the same LAN.

**Web UI with `--auth-mode none`.** Every caller gets `aarnn:control`, and
the web UI warns at startup when it listens beyond loopback. The
`x-nm-runtime-user` header, which picks the workspace namespace, is honoured
only from `NM_WEB_UI_TRUSTED_PROXIES`:
- The value is comma-separated IPs or CIDRs.
- The default is loopback; `none` trusts no peer.
- Other callers act as `NM_WEB_UI_DEFAULT_RUNTIME_USER`, or `anonymous`.

List a reverse proxy only if it overwrites client copies of the header.

**In-repo manifests (`deploy/base`).** The web UI runs with OIDC, secure
cookies and `NM_PRODUCTION_CUTOVER=1`, behind an edge-TLS Route. The
orchestrator has no public Route. All three workloads read the bearer from a
Secret. Create the Secrets before `kubectl apply -k deploy/base`:

```bash
kubectl -n neuromorphic create secret generic aarnn-cluster-auth \
  --from-literal=NM_ORCHESTRATOR_BEARER_TOKEN="$(openssl rand -hex 32)"
kubectl -n neuromorphic create secret generic aarnn-web-ui-oidc \
  --from-literal=NM_OIDC_ISSUER=https://id.example \
  --from-literal=NM_OIDC_CLIENT_ID=aarnn \
  --from-literal=NM_OIDC_CLIENT_SECRET='<secret>' \
  --from-literal=NM_OIDC_REDIRECT_URI=https://aarnn.example/auth/oidc/callback
```

## Authenticated Web UI Workspace Flow

In authenticated mode, the `NETWORK` and `NODE` selectors are driven by
`/api/runtime/status` workspace summaries. If status latency is higher than the
poll interval, overlapping status polls can prevent workspace state from
settling unless requests are serialized.

Runtime checks:

```bash
curl -s -c /tmp/aarnn.cookies -H 'Content-Type: application/json' \
  -d '{"username":"<user>","password":"<pass>"}' \
  https://aarnn.neuralmimicry.ai/api/login >/dev/null

curl -s -b /tmp/aarnn.cookies https://aarnn.neuralmimicry.ai/api/runtime/status \
  | jq '{autoscaler:.autoscaler,workspaces:.workspaces}'
```

UI checks after login:
- `NETWORK` is enabled when workspace summaries exist.
- Selecting `system::neuralmimicry-shared-snn` updates namespace label to `system`.
- `NODE` includes `All nodes` plus distributed node IDs for the selected workspace.

### Access levels and orchestrator targets

Every authenticated `/api` route needs an `aarnn` service-access level from
the caller's Customers session or service-account grant. A signed-in account
without enough access gets `403` with `"error": "forbidden"` and
`required_access_level`. The table lives in `api_access_requirement()` in
`src/bin/web_ui.rs`:

| Level | Routes |
|---|---|
| `request` | `/api/tokens`, `/api/tokens/ledger`, `/api/user/config`, `/api/runtime/tenancy` |
| `observe` | `/api/status`, `/api/snapshot`, `/api/cluster_snapshot`, `/api/activity`, `/api/export`, runtime and workspace reads, FPV and peripheral-session reads, management status |
| `use` | workspace create, control, import, AER inject and grants, FPV submit, peripheral sessions, `/api/aer/*`, `/api/llm/mirror`, `/api/update_network`, `/api/control_network` |
| `control` | workspace delete (research profile), management operations and migrations, and any served route with no entry in the table |

A signed-in account with no explicit `aarnn` grant holds `request` only. The
public routes are `/api/openapi.json`, `/api/config`, `/api/auth/mode`,
`/api/login`, `/api/signup` and `/api/me`.

The cluster routes accept an optional `addr` to pick an orchestrator. The
gateway forwards `NM_ORCHESTRATOR_BEARER_TOKEN` on every cluster call, so
`addr` must name the default orchestrator (`--orchestrator`) or one listed in
`--allowed-orchestrators` / `NM_WEB_UI_ALLOWED_ORCHESTRATORS`
(comma-separated `host:port` or `http(s)://host:port`). Any other `addr` gets
`403` with `"error": "orchestrator_not_allowed"`, and nothing is dialled.
Addresses are compared in canonical `scheme://host:port` form, and addresses
with credentials, a path or a query are refused. Worker nodes are never
chosen by the caller: network-scoped routes dial only the node addresses an
allowed orchestrator reports in its status.

Every cluster call is bounded, so a hung orchestrator or worker returns an
error instead of holding the request open: connecting is bounded by
`NM_ORCHESTRATOR_CONNECT_TIMEOUT_MS` (default 5000) and each call by
`NM_WEB_UI_CLUSTER_RPC_TIMEOUT_MS` (default 120000). Snapshot downloads that
stream a whole network keep their own 6 h bound.

### Request body limits

Each route class has its own body limit. A body over the limit gets `413`
before the gateway reads the rest of it.

| Routes | Default | Setting |
|---|---|---|
| Network and snapshot uploads: workspace create, workspace import, `/api/update_network` | 512 MiB | `NM_GRPC_MAX_MESSAGE_BYTES`, because these bodies are forwarded as one gRPC message |
| AER inject and infer, `/api/aer/stream`, `/api/llm/mirror`, FPV jobs | 64 MiB | `NM_WEB_UI_DATA_BODY_LIMIT_BYTES` |
| Every other `/api` route | 2 MiB | `NM_WEB_UI_BODY_LIMIT_BYTES` |

Values below 64 KiB are ignored. `/api/aer/stream` checks the caller's grant
for the brain before it reads the body when the query names `network_id`.
Otherwise it reads at most the first frame (1 MiB), checks the grant for the
network that frame names, and only then reads further.

With hosted tenancy enabled (`NM_TENANCY_ENTITLEMENTS_URL`), the cluster
routes are also scoped to the caller. Operators holding `aarnn:control` keep
cluster-wide access. For everyone else:
- `/api/status`, `/api/update_network` and `/api/control_network` are refused,
  because loading or starting an orchestrator network bypasses plan quotas.
- `/api/snapshot`, `/api/cluster_snapshot`, `/api/activity` and `/api/export`
  are allowed only when `network_id` exactly matches a workspace ID that the
  caller owns and that no other owner holds.

Refusals return `403` with `"error": "cluster_network_access_denied"`.

### Workspace autosave and IO

The web UI's runtime scheduler saves each running workspace while it steps. A large brain's snapshot is hundreds of MB, and on shared NFS frequent full saves saturate the export for every tenant. On 30 Nov 2026 the production shared brain's 274 MB snapshot, rewritten every 50 steps (about every 27 s), helped starve OctoBot's startup reads.

| Setting | Default | Effect |
|---|---|---|
| `--runtime-autosave-steps N` (web UI flag; SwarmHPC `continuum_tenant_aarnn_runtime_autosave_steps`) | 50 | A full snapshot is considered every N steps. The step count can also be set with `NM_RUNTIME_AUTOSAVE_STEPS` for embedders that use `RuntimeConfig::default()`. |
| `NM_RUNTIME_AUTOSAVE_MIN_INTERVAL_SECS` | 300 | A snapshot is written only when at least this long has passed since the workspace's last save. `0` keeps the step count alone. |
| `NM_RUNTIME_MANIFEST_PERSIST_INTERVAL_MS` | 5000 | On steps without a snapshot, the small progress manifest is written at most this often (it used to be written and synced every step). |

Explicit saves and stops still write a snapshot immediately. On SIGTERM or Ctrl-C the web UI stops accepting connections, then saves every running workspace before exiting; each save is bounded by `NM_RUNTIME_SHUTDOWN_SAVE_TIMEOUT_SECS` (default 20 s, inside Kubernetes' default 30 s grace period). Only a crash or a kill can lose progress, and then at most one autosave interval.

A save or control action (save, reset, repeat, import, delete) first pauses the workspace's scheduler, waits up to 30 s for the in-flight step to finish, and then takes the workspace lease. Before this, a workspace that stepped on every tick could re-take the lease ahead of each retry and starve a manual save until it timed out.

## Cluster gRPC transport

Every internal gRPC connection uses the same settings. This covers the
orchestrator, nodes, web UI and management CLI. A peer that goes silent is
found by HTTP/2 keepalive pings. With the defaults, its connection closes
after about 70 s (ping interval plus timeout) instead of staying half-open
until the OS gives up, which can take hours.

| Setting | Default | Effect |
|---|---|---|
| `NM_GRPC_KEEPALIVE_SECS` | `10` | HTTP/2 ping interval, client and server. `0` turns pings off. |
| `NM_GRPC_KEEPALIVE_TIMEOUT_SECS` | the peer eviction window (`NM_ORCHESTRATOR_PEER_EVICT_SECS`, 60) | A connection whose ping is not answered within this time is closed. |
| `NM_GRPC_TCP_KEEPALIVE_SECS` | `30` | TCP keepalive on every socket. `0` turns it off. The kernel answers these probes, so a busy node does not fail them. |
| `NM_GRPC_SERVER_CONCURRENCY_PER_CONNECTION` | `256` | The most requests one connection runs at once on a server. Further requests queue. The limit counts a stream only until its handler returns, so open spike streams do not use it up. `0` removes the limit. |
| `NM_GRPC_COMPRESSION` | off | `zstd` compresses this process's cluster gRPC traffic: the requests it sends to the orchestrator and nodes, and the responses it receives, including snapshot and warm-copy exports. |

Keepalive must never close a connection sooner than the orchestrator would
evict the peer behind it. Until simulation steps move off the tokio runtime
(audit F01), a node whose workers are busy stepping can be slow to ack pings,
because its connection tasks share that runtime. The eviction window was
raised to 60 s on 12 Dec 2026 so that such nodes are not evicted in the middle
of a multi-GB payload fetch. A ping timeout shorter than that window would cut
the same snapshot and warm-refresh streams. The timeout therefore defaults to
the eviction window. If `NM_GRPC_KEEPALIVE_SECS` plus
`NM_GRPC_KEEPALIVE_TIMEOUT_SECS` comes to less than the window, the process
warns at startup.

Servers in this release accept zstd and answer in zstd when the caller asks
for it. Older servers reject a compressed request with `Unimplemented`. For
that reason:

- Set `NM_GRPC_COMPRESSION=zstd` only after every orchestrator, node and web
  UI runs this release or later.
- Before rolling any of them back, unset the variable and restart the
  clients.

A client without the flag works with servers of either version.

## Promotion

Use the CI workflow dispatch to promote an immutable build into an environment/track alias.

## CI runners

The self-hosted X64 runners share their hosts with heavy research jobs, and GitHub offers a job to a repository-level runner before an organisation-level one, so X64 verification usually lands on the busier host; the `verify` job allows 210 minutes for that.
