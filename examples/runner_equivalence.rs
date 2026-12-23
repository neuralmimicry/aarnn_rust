// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Bit-identity probe for representation-only changes to `Runner`.
//!
//! Loads a snapshot the way a node's `LoadNetwork` does (streaming decode,
//! `Runner::new` with the AARNN defaults, `import_snapshot`), or builds a
//! fresh network from a `NetworkConfig` JSON file, then steps it with fixed
//! seeds and deterministic Bernoulli sensory input. It prints:
//!
//! - `spikes`: an FNV-1a digest of every step's hidden and output spike
//!   vectors, in order (the spike trains);
//! - `state`: a digest of the membrane state (`v_h`, `u_h`, `v_o`) and every
//!   weight matrix, bit for bit;
//! - `snapshot`: a digest of the exact bytes `serde_json` writes for
//!   `Runner::snapshot()` (weights, presence counters as a per-step scan
//!   would leave them, topology, morphology, histories, RNG seed), streamed
//!   so the JSON text is never held in memory;
//! - the structural events the run exercised (`structure_changed/*`
//!   counters, neuron births and removals per layer, morphology synapse
//!   counts).
//!
//! Two builds whose change is representation-only must print the same three
//! digests for the same arguments. `scripts/qa/runner_equivalence.sh` builds
//! a base revision and the working tree and compares them.
//!
//! `Runner::new` draws the initial weights of a network built without
//! morphology from an unseeded generator, so two runs of such a
//! configuration differ even on one build. Export its starting state once
//! (`--steps 0 --export start.json`) and run both builds from that snapshot.
//!
//! Usage:
//!   NM_MORPHO_ASYNC=0 cargo run --release --features growth3d,morpho \
//!     --example runner_equivalence -- --snapshot shared.snapshot.json --steps 200
//!   NM_MORPHO_ASYNC=0 cargo run --release --features growth3d,morpho \
//!     --example runner_equivalence -- --default-config --steps 3000 \
//!     --set growth_enabled=true --set use_morphology=true

use std::collections::BTreeMap;
use std::io::{BufReader, Write};
use std::path::PathBuf;
use std::time::Instant;

use aarnn_rust::config::{LIFParams, NetworkConfig, STDPParams};
use aarnn_rust::runner::Runner;
use aarnn_rust::sim::{Learning, NeuronModel};

struct Args {
    snapshot: Option<PathBuf>,
    config: Option<PathBuf>,
    default_config: bool,
    steps: usize,
    rate_hz: f64,
    seed: u64,
    overrides: Vec<(String, serde_json::Value)>,
    trace_every: usize,
    out: Option<PathBuf>,
    export: Option<PathBuf>,
    node_defaults: bool,
    dump_delays: Option<PathBuf>,
}

fn parse_args() -> Result<Args, String> {
    let mut args = Args {
        snapshot: None,
        config: None,
        default_config: false,
        steps: 200,
        rate_hz: 20.0,
        seed: 0x5eed,
        overrides: Vec::new(),
        trace_every: 0,
        out: None,
        export: None,
        node_defaults: true,
        dump_delays: None,
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        let mut value = |name: &str| it.next().ok_or_else(|| format!("{name} requires a value"));
        match arg.as_str() {
            "--snapshot" => args.snapshot = Some(PathBuf::from(value("--snapshot")?)),
            "--config" => args.config = Some(PathBuf::from(value("--config")?)),
            "--default-config" => args.default_config = true,
            "--steps" => args.steps = value("--steps")?.parse().map_err(|e| format!("{e}"))?,
            "--rate-hz" => {
                args.rate_hz = value("--rate-hz")?.parse().map_err(|e| format!("{e}"))?
            }
            "--seed" => args.seed = value("--seed")?.parse().map_err(|e| format!("{e}"))?,
            "--trace-every" => {
                args.trace_every = value("--trace-every")?
                    .parse()
                    .map_err(|e| format!("{e}"))?
            }
            "--out" => args.out = Some(PathBuf::from(value("--out")?)),
            "--export" => args.export = Some(PathBuf::from(value("--export")?)),
            "--no-node-defaults" => args.node_defaults = false,
            "--dump-delays" => args.dump_delays = Some(PathBuf::from(value("--dump-delays")?)),
            "--set" => {
                let kv = value("--set")?;
                let (k, v) = kv.split_once('=').ok_or("--set expects key=json")?;
                let v: serde_json::Value = serde_json::from_str(v)
                    .unwrap_or_else(|_| serde_json::Value::String(v.to_string()));
                args.overrides.push((k.to_string(), v));
            }
            "--help" | "-h" => {
                return Err(
                    "usage: (--snapshot <path> | --config <net.json> | --default-config) \
                     [--steps N] \
                     [--rate-hz R] [--seed S] [--set key=json]... [--trace-every N] \
                     [--out summary.json] [--export snapshot.json] [--no-node-defaults] \
                     [--dump-delays delays.tsv]"
                        .to_string(),
                );
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    let sources = usize::from(args.snapshot.is_some())
        + usize::from(args.config.is_some())
        + usize::from(args.default_config);
    if sources != 1 {
        return Err(
            "exactly one of --snapshot, --config or --default-config is required".to_string(),
        );
    }
    Ok(args)
}

/// SplitMix64: a small deterministic generator for the input spike trains.
struct SplitMix(u64);

impl SplitMix {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn next_f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// FNV-1a over raw bytes; also a `Write` sink so serialisers can stream
/// into it.
struct Fnv {
    hash: u64,
    bytes: u64,
}

impl Fnv {
    fn new() -> Self {
        Self {
            hash: 0xcbf2_9ce4_8422_2325,
            bytes: 0,
        }
    }
    fn feed(&mut self, b: &[u8]) {
        for &x in b {
            self.hash ^= x as u64;
            self.hash = self.hash.wrapping_mul(0x0100_0000_01b3);
        }
        self.bytes += b.len() as u64;
    }
    fn f64s<'a>(&mut self, it: impl IntoIterator<Item = &'a f64>) {
        for v in it {
            self.feed(&v.to_bits().to_le_bytes());
        }
    }
    fn i8s<'a>(&mut self, it: impl IntoIterator<Item = &'a i8>) {
        for v in it {
            self.feed(&v.to_le_bytes());
        }
    }
    fn len(&mut self, n: usize) {
        self.feed(&(n as u64).to_le_bytes());
    }
    fn hex(&self) -> String {
        format!("{:016x}", self.hash)
    }
}

impl Write for Fnv {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.feed(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn apply_overrides(
    net: &NetworkConfig,
    overrides: &[(String, serde_json::Value)],
) -> Result<NetworkConfig, String> {
    let mut v = serde_json::to_value(net).map_err(|e| e.to_string())?;
    for (k, val) in overrides {
        let obj = v.as_object_mut().ok_or("net is not an object")?;
        if !obj.contains_key(k) {
            return Err(format!("unknown net field {k}"));
        }
        obj.insert(k.clone(), val.clone());
    }
    serde_json::from_value(v).map_err(|e| e.to_string())
}

/// The node's `LoadNetwork` defaults for `neuron_model = "aarnn"`.
fn node_defaults(cfg: &mut NetworkConfig) {
    cfg.growth_enabled = true;
    cfg.use_morphology = true;
    cfg.use_aarnn_delays = true;
    cfg.morpho_growth_enabled = true;
    if cfg.aarnn_velocity <= 0.0 {
        cfg.aarnn_velocity = 10.0;
    }
}

fn build(args: &Args) -> Result<Runner, String> {
    fastrand::seed(args.seed);
    let mut runner = if let Some(path) = &args.snapshot {
        let file = std::fs::File::open(path).map_err(|e| format!("open snapshot: {e}"))?;
        let mut reader = BufReader::with_capacity(1 << 20, file);
        let snap =
            aarnn_rust::runner::decode_snapshot_from_reader_with_profile_backfill(&mut reader)
                .map_err(|e| format!("decode snapshot: {e}"))?;
        let mut cfg = snap.net.clone();
        if args.node_defaults {
            node_defaults(&mut cfg);
        }
        cfg = apply_overrides(&cfg, &args.overrides)?;
        let mut runner = Runner::new(
            LIFParams::default(),
            STDPParams::default(),
            cfg,
            NeuronModel::Aarnn,
            Learning::Aarnn,
        );
        runner
            .import_snapshot(snap)
            .map_err(|e| format!("import failed: {e}"))?;
        runner
    } else {
        let net: NetworkConfig = match &args.config {
            Some(path) => {
                let raw = std::fs::read_to_string(path).map_err(|e| format!("read config: {e}"))?;
                serde_json::from_str(&raw).map_err(|e| format!("config: {e}"))?
            }
            None => NetworkConfig::default(),
        };
        let net = apply_overrides(&net, &args.overrides)?;
        Runner::new(
            LIFParams::default(),
            STDPParams::default(),
            net,
            NeuronModel::Aarnn,
            Learning::Aarnn,
        )
    };
    // One seed for the global generator and the runner's own, so two runs
    // with the same arguments take the same random draws.
    fastrand::seed(args.seed);
    runner.rng = fastrand::Rng::with_seed(args.seed);
    Ok(runner)
}

fn state_digest(r: &Runner) -> String {
    let mut f = Fnv::new();
    for v in &r.v_h {
        f.len(v.len());
        f.f64s(v.iter());
    }
    if let Some(u) = &r.u_h {
        for v in u {
            f.len(v.len());
            f.f64s(v.iter());
        }
    }
    f.len(r.v_o.len());
    f.f64s(r.v_o.iter());
    let mut m = |a: &ndarray::Array2<f64>| {
        f.len(a.nrows());
        f.len(a.ncols());
        f.f64s(a.iter());
    };
    m(&r.w_in);
    r.w_hh_fwd.iter().for_each(&mut m);
    r.w_hh_bwd.iter().for_each(&mut m);
    r.w_hh_rec.iter().for_each(&mut m);
    m(&r.w_out);
    r.w_gap.iter().for_each(&mut m);
    f.hex()
}

#[cfg(all(feature = "morpho", feature = "growth3d"))]
fn morph_synapses(r: &Runner) -> usize {
    r.morph.synapses.len()
}

#[cfg(not(all(feature = "morpho", feature = "growth3d")))]
fn morph_synapses(_: &Runner) -> usize {
    0
}

/// Heap bytes of the runner's large containers (`heap_bytes_breakdown`)
/// plus the morphology's segment lists, in total and per morphology
/// synapse, with the record sizes behind them.
#[cfg(all(feature = "morpho", feature = "growth3d"))]
fn memory_summary(r: &Runner) -> serde_json::Value {
    use aarnn_rust::morphology::{AxonSeg, DendSeg, Synapse};
    use std::mem::size_of;
    let m = &r.morph;
    let axons = m
        .axons
        .iter()
        .flatten()
        .chain(&m.sensory_axons)
        .chain(&m.output_axons);
    let (axon_segments, axon_capacity) = axons.fold((0, 0), |(n, c), a| {
        (n + a.segments.len(), c + a.segments.capacity())
    });
    let dendrites = m
        .dendrites
        .iter()
        .flatten()
        .chain(&m.sensory_dendrites)
        .chain(&m.output_dendrites);
    let (dendrite_segments, dendrite_capacity) = dendrites.fold((0, 0), |(n, c), d| {
        (n + d.tree.branches.len(), c + d.tree.branches.capacity())
    });
    let n = m.synapses.len();
    let mut heap: Vec<(String, usize)> = r
        .heap_bytes_breakdown()
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
    heap.push((
        "axon segments".to_string(),
        axon_capacity * size_of::<AxonSeg>(),
    ));
    heap.push((
        "dendrite segments".to_string(),
        dendrite_capacity * size_of::<DendSeg>(),
    ));
    let per_synapse: serde_json::Map<String, serde_json::Value> = heap
        .iter()
        .map(|(k, v)| (k.clone(), serde_json::json!(*v as f64 / n.max(1) as f64)))
        .collect();
    serde_json::json!({
        "synapses": n,
        "synapse_capacity": m.synapses.capacity(),
        "axon_segments": axon_segments,
        "dendrite_segments": dendrite_segments,
        "size_of": {
            "Synapse": size_of::<Synapse>(),
            "AxonSeg": size_of::<AxonSeg>(),
            "DendSeg": size_of::<DendSeg>(),
        },
        "heap_bytes": heap
            .iter()
            .map(|(k, v)| (k.clone(), serde_json::json!(*v)))
            .collect::<serde_json::Map<String, serde_json::Value>>(),
        "heap_bytes_per_synapse": per_synapse,
        "site_census": m.site_census(r.net.num_hidden_layers),
    })
}

#[cfg(not(all(feature = "morpho", feature = "growth3d")))]
fn memory_summary(_: &Runner) -> serde_json::Value {
    serde_json::Value::Null
}

/// Every morphology synapse's route delay (steps) and attenuation as the
/// runtime computes them now, one `index steps attenuation` line each, and
/// their digest.
#[cfg(all(feature = "morpho", feature = "growth3d"))]
fn delays(r: &Runner, out: Option<&std::path::Path>) -> String {
    let mut f = Fnv::new();
    let mut lines = String::new();
    for si in 0..r.morph.synapses.len() {
        let (steps, atten) = r.syn_delay_and_atten(si);
        f.feed(&(steps as u64).to_le_bytes());
        f.feed(&atten.to_bits().to_le_bytes());
        if out.is_some() {
            lines.push_str(&format!("{si}\t{steps}\t{atten:.17e}\n"));
        }
    }
    if let Some(path) = out {
        std::fs::write(path, lines).expect("write delays");
    }
    f.hex()
}

#[cfg(not(all(feature = "morpho", feature = "growth3d")))]
fn delays(_: &Runner, _: Option<&std::path::Path>) -> String {
    String::new()
}

fn main() {
    if std::env::var_os("NM_METRICS_REPORT_INTERVAL_MS").is_none() {
        // The periodic metrics report drains the `structure_changed/*`
        // counters this probe reads; keep it from firing during the run.
        // SAFETY: no other thread exists yet.
        unsafe { std::env::set_var("NM_METRICS_REPORT_INTERVAL_MS", "1000000000000") };
    }
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };
    let t_load = Instant::now();
    let mut r = match build(&args) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };
    let layers0: Vec<usize> = (0..r.net.num_hidden_layers)
        .map(|l| r.layer_size(l))
        .collect();
    let syn0 = morph_synapses(&r);
    eprintln!(
        "[equiv] loaded in {:.1}s: layers={layers0:?} sensory={} outputs={} morph_synapses={syn0} \
         growth={} morphology={} morpho_growth={} pruning_delay_ms={}",
        t_load.elapsed().as_secs_f64(),
        r.net.num_sensory_neurons,
        r.net.num_output_neurons,
        r.net.growth_enabled,
        r.net.use_morphology,
        r.net.morpho_growth_enabled,
        r.net.neuron_removal_delay_ms,
    );
    let _ = aarnn_rust::obs::Metrics::global().drain();
    let mut rng = SplitMix(args.seed ^ 0xC0FFEE);
    let mut spikes = Fnv::new();
    let mut spike_count = 0u64;
    let mut births = vec![0u64; r.net.num_hidden_layers];
    let mut removals = vec![0u64; r.net.num_hidden_layers];
    let mut events: BTreeMap<&'static str, u64> = BTreeMap::new();
    let mut syn_min = syn0;
    let mut syn_max = syn0;
    let mut step_ms = Vec::with_capacity(args.steps);
    let mut prev: Vec<usize> = layers0.clone();
    for step in 0..args.steps {
        let p = (args.rate_hz * r.lif.dt / 1000.0).clamp(0.0, 1.0);
        let s: Vec<i8> = (0..r.net.num_sensory_neurons)
            .map(|_| i8::from(p > 0.0 && rng.next_f64() < p))
            .collect();
        let t0 = Instant::now();
        r.step(Some(&s));
        step_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
        spikes.len(r.last_spk_h.len());
        for a in &r.last_spk_h {
            spikes.len(a.len());
            spikes.i8s(a.iter());
            spike_count += a.iter().filter(|&&v| v != 0).count() as u64;
        }
        spikes.len(r.last_spk_o.len());
        spikes.i8s(r.last_spk_o.iter());
        let now: Vec<usize> = (0..r.net.num_hidden_layers)
            .map(|l| r.layer_size(l))
            .collect();
        for l in 0..now.len().min(prev.len()) {
            if now[l] > prev[l] {
                births[l] += (now[l] - prev[l]) as u64;
            } else {
                removals[l] += (prev[l] - now[l]) as u64;
            }
        }
        prev = now;
        let syn = morph_synapses(&r);
        syn_min = syn_min.min(syn);
        syn_max = syn_max.max(syn);
        for (name, hits, _) in aarnn_rust::obs::Metrics::global().drain() {
            if name.starts_with("structure_changed/") {
                *events.entry(name).or_default() += hits;
            }
        }
        if args.trace_every > 0 && (step + 1) % args.trace_every == 0 {
            eprintln!(
                "[equiv] step {} spikes={} state={} layers={:?} morph_synapses={syn}",
                step + 1,
                spikes.hex(),
                state_digest(&r),
                prev
            );
        }
    }
    let state = state_digest(&r);
    let delay_digest = delays(&r, args.dump_delays.as_deref());
    let mut snap_fnv = Fnv::new();
    let t_snap = Instant::now();
    serde_json::to_writer(&mut snap_fnv, &r.snapshot()).expect("serialise snapshot");
    let snapshot_s = t_snap.elapsed().as_secs_f64();
    if let Some(path) = &args.export {
        // The final state as a snapshot file another build can `--snapshot`
        // (with `--steps 0`, a fixed starting point for networks whose
        // construction draws unseeded random weights).
        let file = std::fs::File::create(path).expect("create export");
        let mut w = std::io::BufWriter::with_capacity(1 << 20, file);
        serde_json::to_writer(&mut w, &r.snapshot()).expect("write export");
        w.flush().expect("flush export");
    }
    let mut sorted = step_ms.clone();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let mean_ms = step_ms.iter().sum::<f64>() / step_ms.len().max(1) as f64;
    let p50 = sorted.get(sorted.len() / 2).copied().unwrap_or(0.0);
    let summary = serde_json::json!({
        "steps": args.steps,
        "t": r.t,
        "digests": {
            "spikes": spikes.hex(),
            "state": state,
            "snapshot": snap_fnv.hex(),
            "delays": delay_digest,
        },
        "memory": memory_summary(&r),
        "snapshot_json_bytes": snap_fnv.bytes,
        "hidden_spikes": spike_count,
        "layers_start": layers0,
        "layers_end": prev,
        "neuron_births": births,
        "neuron_removals": removals,
        "morph_synapses": {"start": syn0, "min": syn_min, "max": syn_max,
            "end": morph_synapses(&r)},
        "structure_events": events,
        "step_ms": {"mean": mean_ms, "p50": p50},
        "snapshot_export_s": snapshot_s,
    });
    println!("{}", serde_json::to_string_pretty(&summary).unwrap());
    if let Some(path) = &args.out {
        std::fs::write(path, serde_json::to_string_pretty(&summary).unwrap())
            .expect("write summary");
    }
}
