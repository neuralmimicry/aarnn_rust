// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! SONATA circuits as AARNN networks.
//!
//! The reading, the lossless store, the exporter, the topology inference
//! and the mapping live in the `aarnn-sonata` crate (pure Rust, local files
//! only); this module is the runtime's entry point: convert a circuit to a
//! native snapshot and import it into a [`Runner`], for the CLI, the egui
//! import menu and the web UI's workspace import.
//!
//! The import reads files on the calling thread and never touches a running
//! network: run it on a worker thread, then hand the snapshot JSON to the
//! runner (the UI's `ImportNetworkWithReply` path), so loading a circuit
//! does not pause other networks.

use std::path::{Path, PathBuf};

use serde_json::Value;

pub use aarnn_sonata::channels::ChannelIndex;
pub use aarnn_sonata::error::{ErrorKind, SonataError, SonataResult};
pub use aarnn_sonata::fidelity::{FidelityChoice, FidelityRequest, ResourceBudget};
pub use aarnn_sonata::map::MapOptions;
pub use aarnn_sonata::topology::{NeuronTopology as SonataTopology, TopologyInference};
pub use aarnn_sonata::{
    BodyBinding, CircuitStore, CircuitSummary, Hooks, ImportOptions, Progress, Selector, import,
    inspect,
};

use crate::runner::Runner;

/// What to read and how to map it.
#[derive(Clone, Debug, Default)]
pub struct SonataImportRequest {
    pub import: ImportOptions,
    pub map: MapOptions,
}

pub struct SonataConverted {
    /// Native AARNN snapshot (`Runner::import_network_json` input).
    pub snapshot_json: String,
    /// Mapping report: counts, assumptions, per-type values, fidelity, gaps.
    pub report: Value,
}

fn typed(e: anyhow::Error) -> SonataError {
    SonataError::from_anyhow(e)
}

fn map_store(store: CircuitStore, req: &SonataImportRequest) -> SonataResult<SonataConverted> {
    req.import.hooks.check().map_err(typed)?;
    req.import.hooks.report("mapping", 0, 1, "AARNN snapshot");
    let mut buf: Vec<u8> = Vec::new();
    let report = aarnn_sonata::map::write_snapshot(&store, &req.map, &mut buf)?;
    drop(store);
    let snapshot_json = String::from_utf8(buf).map_err(|e| {
        SonataError::new(ErrorKind::Internal, format!("snapshot is not UTF-8: {e}"))
    })?;
    Ok(SonataConverted {
        snapshot_json,
        report,
    })
}

/// Read a circuit and map it to a native snapshot.
pub fn convert(config: &Path, req: &SonataImportRequest) -> SonataResult<SonataConverted> {
    let store = import(config, &req.import)?;
    map_store(store, req)
}

/// [`convert`] for a server that takes the circuit path from a client:
/// the configuration and every file the import read must lie under `root`
/// (after resolving links and `..`), so a request cannot pull other server
/// files into a network it can then export.
pub fn convert_confined(
    root: &Path,
    config: &Path,
    req: &SonataImportRequest,
) -> SonataResult<SonataConverted> {
    let root = std::fs::canonicalize(root).map_err(|e| {
        SonataError::new(ErrorKind::Disabled, format!("SONATA root unusable: {e}")).with_path(root)
    })?;
    let inside = |p: &Path| -> SonataResult<PathBuf> {
        let c = std::fs::canonicalize(p)
            .map_err(|e| SonataError::new(ErrorKind::NotFound, e.to_string()).with_path(p))?;
        if !c.starts_with(&root) {
            return Err(SonataError::new(
                ErrorKind::OutsideRoot,
                "path is outside the SONATA root",
            )
            .with_path(p));
        }
        Ok(c)
    };
    let config = inside(&if config.is_absolute() {
        config.to_path_buf()
    } else {
        root.join(config)
    })?;
    // Check what the configuration points at before reading any of it.
    let cfg = aarnn_sonata::config::CircuitConfig::load(&config).map_err(typed)?;
    for p in cfg.referenced_paths() {
        if p.exists() {
            inside(&p)?;
        }
    }
    drop(cfg);
    let base = config.parent().map(Path::to_path_buf).unwrap_or_default();
    let store = import(&config, &req.import)?;
    for rel in store.source_files() {
        inside(&base.join(rel))?;
    }
    map_store(store, req)
}

impl Runner {
    /// Convert a SONATA circuit and import it into this runner; returns the
    /// mapping report. This reads files while `self` is borrowed: callers
    /// holding a shared runner lock should call [`convert`] on a worker
    /// thread first and import the snapshot JSON under the lock.
    pub fn import_sonata(
        &mut self,
        config: &Path,
        req: &SonataImportRequest,
    ) -> SonataResult<Value> {
        let c = convert(config, req)?;
        self.import_network_json(&c.snapshot_json).map_err(typed)?;
        Ok(c.report)
    }
}

/// A request from JSON (web UI workspace import, kind `sonata`):
/// `{"config_path": "...", "node_set"?, "populations"?: [..],
///   "sphere"?: [x, y, z, r], "max_cells"?, "virtual_inputs"?,
///   "morphologies"?, "outputs"?, "inputs"?, "stimulus_weight"?,
///   "synapse_weight"?, "max_hidden"?,
///   "species"?, "fidelity"?: {"mode": "auto", "budget": {..}} |
///   {"mode": "fixed", "depth": d, "morph": m},
///   "body"?: binding object | embodiment graph object | "path.json"}`.
pub fn request_from_json(v: &Value) -> SonataResult<(PathBuf, SonataImportRequest)> {
    request_from_json_in(v, None)
}

/// A path named by a request: relative to `base`, and inside `root` when a
/// root confines the server.
fn confined_path(root: Option<&Path>, base: &Path, p: &str) -> anyhow::Result<PathBuf> {
    let path = base.join(p);
    let Some(root) = root else {
        return Ok(path);
    };
    let root = std::fs::canonicalize(root).map_err(|e| {
        SonataError::new(ErrorKind::Disabled, format!("SONATA root unusable: {e}"))
            .with_path(root)
            .into_anyhow()
    })?;
    let c = std::fs::canonicalize(&path).map_err(|e| {
        SonataError::new(ErrorKind::NotFound, e.to_string())
            .with_path(&path)
            .into_anyhow()
    })?;
    if !c.starts_with(&root) {
        return Err(
            SonataError::new(ErrorKind::OutsideRoot, "path is outside the SONATA root")
                .with_path(&path)
                .into_anyhow(),
        );
    }
    Ok(c)
}

/// A body binding from a request: an inline binding or embodiment graph,
/// or the path of either; files it names must lie inside `root`, if given.
fn body_from_json(b: &Value, root: Option<&Path>) -> SonataResult<BodyBinding> {
    let base = root.map(Path::to_path_buf).unwrap_or_default();
    let parsed = match b {
        Value::String(p) => confined_path(root, &base, p).and_then(|path| {
            let text = std::fs::read_to_string(&path).map_err(|e| {
                SonataError::new(ErrorKind::Io, e.to_string())
                    .with_path(&path)
                    .into_anyhow()
            })?;
            let v: Value = serde_json::from_str(&text).map_err(|e| {
                SonataError::new(ErrorKind::InvalidConfig, format!("body binding: {e}"))
                    .with_path(&path)
                    .into_anyhow()
            })?;
            let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
            BodyBinding::from_value(&v, &|g: &str| confined_path(root, &dir, g))
        }),
        Value::Object(_) => BodyBinding::from_value(b, &|g: &str| confined_path(root, &base, g)),
        _ => Err(SonataError::new(
            ErrorKind::InvalidConfig,
            "\"body\" is a binding object, an embodiment graph or a path",
        )
        .into_anyhow()),
    };
    parsed.map_err(typed)
}

/// [`request_from_json`] with files named by the request (body bindings)
/// resolved against, and confined to, `root`.
pub fn request_from_json_in(
    v: &Value,
    root: Option<&Path>,
) -> SonataResult<(PathBuf, SonataImportRequest)> {
    let bad = |m: &str| SonataError::new(ErrorKind::InvalidConfig, m.to_string());
    let path = v
        .get("config_path")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            bad("sonata import needs \"config_path\" (a circuit_config.json on the server)")
        })?;
    let mut req = SonataImportRequest::default();
    let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
    req.import.node_set = s("node_set");
    if let Some(p) = v.get("populations").and_then(Value::as_array) {
        req.import.populations = p
            .iter()
            .filter_map(|x| x.as_str().map(str::to_string))
            .collect();
    }
    if let Some(a) = v.get("sphere").and_then(Value::as_array) {
        let f: Vec<f64> = a.iter().filter_map(Value::as_f64).collect();
        if f.len() != 4 {
            return Err(bad("\"sphere\" is [x, y, z, r]"));
        }
        req.import.sphere = Some(([f[0], f[1], f[2]], f[3]));
    }
    req.import.max_cells = v
        .get("max_cells")
        .and_then(Value::as_u64)
        .map(|x| x as usize);
    if let Some(b) = v.get("virtual_inputs").and_then(Value::as_bool) {
        req.import.virtual_inputs = b;
    }
    if let Some(b) = v.get("morphologies").and_then(Value::as_bool) {
        req.import.morphologies = b;
    }
    req.map.output_node_set = s("outputs");
    req.map.input_node_set = s("inputs");
    if let Some(x) = v.get("stimulus_weight").and_then(Value::as_f64) {
        req.map.stimulus_weight = x;
    }
    if let Some(x) = v.get("synapse_weight").and_then(Value::as_f64) {
        req.map.synapse_weight = x;
    }
    if let Some(x) = v.get("max_hidden").and_then(Value::as_u64) {
        req.map.max_hidden = x as usize;
    }
    req.map.species = s("species");
    if let Some(f) = v.get("fidelity") {
        req.map.fidelity =
            serde_json::from_value(f.clone()).map_err(|e| bad(&format!("\"fidelity\": {e}")))?;
    }
    if let Some(b) = v.get("body").filter(|b| !b.is_null()) {
        req.map.body = Some(body_from_json(b, root)?);
    }
    Ok((PathBuf::from(path), req))
}

/// Resources of this machine for the fidelity ladder: its cores and the
/// memory available now, at real-time pacing (10 ms steps). No GPU or FPAA
/// is assumed: those join through the distributed resource policy.
pub fn local_budget() -> ResourceBudget {
    let mut b = ResourceBudget::default();
    if let Ok(n) = std::thread::available_parallelism() {
        b.cores = n.get() as u32;
    }
    if let Ok(text) = std::fs::read_to_string("/proc/meminfo") {
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("MemAvailable:") {
                let kib = rest.trim().trim_end_matches("kB").trim();
                if let Ok(k) = kib.parse::<u64>() {
                    b.memory_bytes = k * 1024;
                }
            }
        }
    }
    b
}

/// One-line summary of a mapping report for status bars and logs.
pub fn report_summary(report: &Value) -> String {
    let c = &report["counts"];
    let f = &report["fidelity"];
    let n = |v: &Value| v.as_u64().unwrap_or(0);
    format!(
        "SONATA: {} sensory, {} hidden, {} outputs; {} chemical rows ({} synapses), {} gap junction rows; depth {} morph {}; topology {}",
        n(&c["sensory"]),
        n(&c["hidden"]),
        n(&c["outputs"]),
        n(&c["chemical_rows"]),
        n(&c["synapses"]),
        n(&c["electrical_rows"]),
        f["depth"],
        f["morph"],
        report["topology_classes"]
    )
}

/// Environment variable naming the directory a server may import SONATA
/// circuits from (`AARNN_SONATA_ROOT`). Unset: server imports are off.
pub const SONATA_ROOT_ENV: &str = "AARNN_SONATA_ROOT";

/// Server-side conversion of a JSON request (see [`request_from_json`]),
/// confined to [`SONATA_ROOT_ENV`]; budget defaults to this machine's.
pub fn convert_from_request_json(request_json: &str) -> SonataResult<SonataConverted> {
    let root = std::env::var_os(SONATA_ROOT_ENV).ok_or_else(|| {
        SonataError::new(
            ErrorKind::Disabled,
            format!("SONATA import is off on this server: set {SONATA_ROOT_ENV} to the circuits directory"),
        )
    })?;
    let v: Value = serde_json::from_str(request_json).map_err(|e| {
        SonataError::new(
            ErrorKind::InvalidConfig,
            format!("SONATA request JSON: {e}"),
        )
    })?;
    let (path, mut req) = request_from_json_in(&v, Some(Path::new(&root)))?;
    if v.get("fidelity").is_none() {
        req.map.fidelity = FidelityRequest::Auto {
            budget: local_budget(),
        };
    }
    convert_confined(Path::new(&root), &path, &req)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{LIFParams, NetworkConfig, STDPParams};
    use crate::sim::{Learning, NeuronModel};
    use aarnn_sonata::check::store_from_snapshot;

    /// A scratch directory removed on drop.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Self {
            let p = std::env::temp_dir().join(format!(
                "aarnn-sonata-{tag}-{}-{}",
                std::process::id(),
                fastrand::u64(..)
            ));
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn runner() -> Runner {
        let net = NetworkConfig {
            clumping_design: crate::config::ClumpingDesign::None,
            brain_regions: Vec::new(),
            num_hidden_layers: 1,
            num_hidden_per_layer_initial: 1,
            ..NetworkConfig::default()
        };
        Runner::new(
            LIFParams::default(),
            STDPParams::default(),
            net,
            NeuronModel::Aarnn,
            Learning::Aarnn,
        )
    }

    fn fixed(depth: u8, morph: u8) -> SonataImportRequest {
        let mut req = SonataImportRequest::default();
        req.map.fidelity = FidelityRequest::Fixed { depth, morph };
        req
    }

    /// Fixture -> runner: the network runs with activity, keeps growth on,
    /// and its snapshot still carries the whole SONATA circuit.
    #[test]
    fn fixture_imports_runs_and_round_trips_through_the_runner() {
        let dir = Scratch::new("fixture");
        let cfg = aarnn_sonata::fixture::write(dir.path()).unwrap();
        let req = fixed(3, 0);
        let original = import(&cfg, &req.import).unwrap();
        let mut r = runner();
        let report = r.import_sonata(&cfg, &req).unwrap();
        assert_eq!(report["counts"]["hidden"], 7);
        assert!(r.net.growth_enabled);
        assert_eq!(r.net.aarnn_layer_depth, 3);
        assert!(r.connectome_labels.is_some());
        assert_eq!(r.net.num_sensory_neurons, 3);

        let drive = vec![1i8; r.net.num_sensory_neurons];
        let mut spikes = 0usize;
        for _ in 0..400 {
            let out = r.step(Some(&drive));
            spikes += out
                .spk_h
                .iter()
                .map(|l| l.iter().filter(|&&s| s != 0).count())
                .sum::<usize>();
        }
        assert!(spikes > 0, "no hidden activity in 400 steps");

        // Snapshot -> JSON -> store: the circuit comes back field by field.
        let json = r.export_network_json().unwrap();
        let v: Value = serde_json::from_str(&json).unwrap();
        let back = store_from_snapshot(&v).unwrap();
        assert!(
            original.diff(&back).is_empty(),
            "{:?}",
            original.diff(&back)
        );

        // And through a second runner's import.
        let mut r2 = runner();
        r2.import_network_json(&json).unwrap();
        let v2: Value = serde_json::from_str(&r2.export_network_json().unwrap()).unwrap();
        let back2 = store_from_snapshot(&v2).unwrap();
        assert!(original.diff(&back2).is_empty());
        assert_eq!(
            r2.net.aarnn_neuron_topologies,
            r.net.aarnn_neuron_topologies
        );
    }

    /// With morphology on, fly cells grow unipolar: neurites leave from a
    /// junction off the soma and the initiation site sits there.
    #[cfg(all(feature = "morpho", feature = "growth3d"))]
    #[test]
    fn fly_cells_take_unipolar_geometry() {
        use crate::config::NeuronTopology;
        let dir = Scratch::new("fixture");
        let cfg = aarnn_sonata::fixture::write(dir.path()).unwrap();
        let mut r = runner();
        r.import_sonata(&cfg, &fixed(1, 1)).unwrap();
        assert!(r.net.use_morphology);
        let somas: Vec<_> = r.morph.somas.iter().flatten().collect();
        let uni: Vec<_> = somas
            .iter()
            .filter(|s| s.topology == NeuronTopology::Unipolar)
            .collect();
        let multi = somas
            .iter()
            .filter(|s| s.topology == NeuronTopology::Multipolar)
            .count();
        assert_eq!(uni.len(), 2, "two fly cells");
        assert!(multi >= 5);
        for s in uni {
            let root = s.neurite_root.expect("unipolar cell has a neurite root");
            assert!(root.dist(s.pos) > 0.0);
            let site = s.initiation_site.expect("initiation site");
            assert!(site.dist(root) < 1e-6);
        }
        let _ = r.step(None);
    }

    /// Per-synapse placement (section and segment ids, section positions,
    /// segment offsets, centre and surface points, both sides) survives
    /// import -> runner with slim morphology records -> snapshot -> reload,
    /// bit for bit. The runner's records hold one procedural contact per
    /// connection; SONATA's per-synapse values stay typed in the store.
    #[cfg(all(feature = "morpho", feature = "growth3d"))]
    #[test]
    fn synapse_placement_survives_slim_snapshots_bit_for_bit() {
        const PLACEMENT: [&str; 22] = [
            "afferent_section_id",
            "afferent_section_pos",
            "afferent_section_type",
            "afferent_segment_id",
            "afferent_segment_offset",
            "afferent_center_x",
            "afferent_center_y",
            "afferent_center_z",
            "afferent_surface_x",
            "afferent_surface_y",
            "afferent_surface_z",
            "efferent_section_id",
            "efferent_section_pos",
            "efferent_segment_id",
            "efferent_segment_offset",
            "efferent_center_x",
            "efferent_center_y",
            "efferent_center_z",
            "efferent_surface_x",
            "efferent_surface_y",
            "efferent_surface_z",
            "nsyns",
        ];
        fn edges_group(store: &aarnn_sonata::CircuitStore) -> aarnn_sonata::h5::H5Group {
            store
                .h5_files
                .iter()
                .find(|f| f.rel_path.ends_with("local_edges.h5"))
                .and_then(|f| f.root.path("edges/cortex__cortex/0"))
                .cloned()
                .expect("cortex edge group 0")
        }
        let dir = Scratch::new("placement");
        let cfg = aarnn_sonata::fixture::write(dir.path()).unwrap();
        let req = fixed(1, 1);
        let original = import(&cfg, &req.import).unwrap();
        let source = edges_group(&original);
        let mut r = runner();
        r.import_sonata(&cfg, &req).unwrap();
        assert!(r.net.use_morphology);
        assert!(!r.morph.synapses.is_empty());
        for _ in 0..20 {
            let _ = r.step(None);
        }
        let json = r.export_network_json().unwrap();
        let v: Value = serde_json::from_str(&json).unwrap();
        let state = &v["runtime_state"];
        assert_eq!(state["morph_format"], 1, "slim morphology format");
        let record = &state["morph"]["synapses"][0];
        for dropped in ["weight", "p_release", "delay_ms", "bend"] {
            assert!(record.get(dropped).is_none(), "{dropped} in {record}");
        }
        let mut r2 = runner();
        r2.import_network_json(&json).unwrap();
        assert_eq!(r2.morph.synapses.len(), r.morph.synapses.len());
        let v2: Value = serde_json::from_str(&r2.export_network_json().unwrap()).unwrap();
        for (label, snapshot) in [("exported", &v), ("reloaded", &v2)] {
            let back = store_from_snapshot(snapshot).unwrap();
            assert!(
                original.diff(&back).is_empty(),
                "{label}: {:?}",
                original.diff(&back)
            );
            let group = edges_group(&back);
            for name in PLACEMENT {
                let a = source
                    .dataset(name)
                    .unwrap_or_else(|| panic!("the fixture lacks {name}"));
                let b = group
                    .dataset(name)
                    .unwrap_or_else(|| panic!("{label}: {name} lost"));
                assert_eq!(a, b, "{label}: {name}");
                // Values serialise as their little-endian bytes: equal
                // serialisations are equal bits.
                assert_eq!(
                    serde_json::to_value(&a.values).unwrap(),
                    serde_json::to_value(&b.values).unwrap(),
                    "{label}: {name} bits"
                );
            }
        }
    }

    #[test]
    fn server_import_is_confined_to_the_root() {
        let dir = Scratch::new("fixture");
        let cfg = aarnn_sonata::fixture::write(dir.path()).unwrap();
        let other = Scratch::new("other");
        let req = fixed(1, 0);
        assert!(convert_confined(other.path(), &cfg, &req).is_err());
        assert!(convert_confined(dir.path(), Path::new("circuit_config.json"), &req).is_ok());
        // A configuration that points outside the root is refused before
        // anything it names is read.
        let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
        v["node_sets_file"] = Value::String(other.path().join("x.json").display().to_string());
        std::fs::write(other.path().join("x.json"), "{}").unwrap();
        let bad = dir.path().join("bad_config.json");
        std::fs::write(&bad, v.to_string()).unwrap();
        let e = convert_confined(dir.path(), &bad, &req).err().unwrap();
        assert_eq!(e.kind, ErrorKind::OutsideRoot, "{e}");
    }

    #[test]
    fn request_json_parses_selection_and_fidelity() {
        let v = serde_json::json!({
            "config_path": "c/circuit_config.json",
            "node_set": "Layer5",
            "populations": ["cortex"],
            "sphere": [0.0, 1.0, 2.0, 50.0],
            "max_cells": 10,
            "fidelity": {"mode": "fixed", "depth": 2, "morph": 0}
        });
        let (p, req) = request_from_json(&v).unwrap();
        assert_eq!(p, PathBuf::from("c/circuit_config.json"));
        assert_eq!(req.import.node_set.as_deref(), Some("Layer5"));
        assert_eq!(req.import.sphere, Some(([0.0, 1.0, 2.0], 50.0)));
        assert!(matches!(
            req.map.fidelity,
            FidelityRequest::Fixed { depth: 2, morph: 0 }
        ));
    }

    /// A circuit bound to the hexapod body runs with the robot's own
    /// channel layout; a binding file outside the server root is refused.
    #[test]
    fn body_bound_network_runs_with_the_robots_channels() {
        let dir = Scratch::new("fixture");
        aarnn_sonata::fixture::write(dir.path()).unwrap();
        let graph = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("sim/content/embodiments/graphs/hexapod.json");
        std::fs::copy(&graph, dir.path().join("hexapod.json")).unwrap();
        let v = serde_json::json!({
            "config_path": "circuit_config.json",
            "fidelity": {"mode": "fixed", "depth": 1, "morph": 0},
            "body": {"graph": "hexapod.json",
                     "map": {"hex_s_18_lf_foot": {"node_set": "inputs"},
                             "hex_o_000_lf_coxa": {"node_set": "pyr"}}}
        });
        let (path, req) = request_from_json_in(&v, Some(dir.path())).unwrap();
        let c = convert_confined(dir.path(), &path, &req).unwrap();
        let mut r = runner();
        r.import_network_json(&c.snapshot_json).unwrap();
        assert_eq!(r.net.num_sensory_neurons, 34);
        assert_eq!(r.net.num_output_neurons, 18);
        let mut drive = vec![0i8; 34];
        drive[18] = 1;
        let mut spikes = 0usize;
        for _ in 0..400 {
            let out = r.step(Some(&drive));
            spikes += out
                .spk_h
                .iter()
                .map(|l| l.iter().filter(|&&s| s != 0).count())
                .sum::<usize>();
        }
        assert!(spikes > 0, "the foot channel drives no hidden activity");

        let other = Scratch::new("other");
        std::fs::copy(&graph, other.path().join("hexapod.json")).unwrap();
        let v = serde_json::json!({
            "config_path": "circuit_config.json",
            "body": other.path().join("hexapod.json").display().to_string()
        });
        let e = request_from_json_in(&v, Some(dir.path())).err().unwrap();
        assert_eq!(e.kind, ErrorKind::OutsideRoot, "{e}");
    }
}
