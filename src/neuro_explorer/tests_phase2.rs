// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Tests of phase 2: SONATA operations, ion channels, synaptome,
//! campaigns, atlas and Embody launch planning.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use serde_json::{Value, json};

use super::Task;
use super::embody::{self, Engine, NetworkIo};
use super::library::LibraryEntry;
use super::morph::{NeuronTopology, TopologyHints, canonical};
use super::single_neuron::{CellSpec, TierRequest, simulate};
use super::{atlas, campaign, channels, form, launch, sonata_ops, synaptome};

/// A scratch directory removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!(
            "aarnn-ne2-{tag}-{}-{}",
            std::process::id(),
            fastrand::u64(..)
        ));
        std::fs::create_dir_all(&p).unwrap();
        Scratch(p)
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

fn repo_embodiments() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("sim/content/embodiments")
}

#[test]
fn fidelity_ladder_estimates_each_level_for_a_circuit() {
    use aarnn_sonata::fidelity::CircuitSize;
    let small = CircuitSize {
        sensory: 4,
        hidden: 30,
        outputs: 4,
        connections: 120,
        synapses: 120,
        ..CircuitSize::default()
    };
    let big = CircuitSize {
        hidden: 400,
        connections: 45_000,
        synapses: 45_000,
        ..small
    };
    let l = sonata_ops::ladder_for(Some(small), Some("test".into()));
    // Every executable tier at every morphological level, never the
    // planned HH tier.
    assert_eq!(l.costs.len(), 4 * (l.depth_executable_max as usize + 1));
    assert!(l.cost(4, 0).is_none());
    let p0 = l.cost(1, 0).unwrap().step_ms;
    let p1 = l.cost(1, 1).unwrap().step_ms;
    assert!(p1 > p0, "morphology costs more per step");
    assert!(l.auto.is_some());
    // Morph 1 costs ~0.4 ms per connection per step: a large circuit
    // takes far longer per step than a small one at that level.
    let lb = sonata_ops::ladder_for(Some(big), None);
    assert!(lb.cost(1, 1).unwrap().step_ms > 10.0 * p1);
    assert_eq!(lb.auto.as_ref().unwrap().morph, 0);
}

#[test]
fn fidelity_ladder_lists_hh_as_planned() {
    let l = sonata_ops::ladder();
    let hh = l
        .depth
        .iter()
        .find(|d| d.level == 4)
        .expect("tier 4 listed");
    assert!(!hh.executable);
    assert_eq!(hh.status, "planned (HH kinetics)");
    assert!(l.depth.iter().filter(|d| d.executable).count() >= 4);
    assert!(l.costs.is_empty() && l.auto.is_none());
    assert!(
        sonata_ops::Fidelity::Fixed { depth: 4, morph: 0 }
            .validate()
            .unwrap_err()
            .contains("planned")
    );
    assert!(
        sonata_ops::Fidelity::Fixed { depth: 2, morph: 1 }
            .validate()
            .is_ok()
    );
    assert!(
        sonata_ops::Fidelity::Fixed { depth: 1, morph: 3 }
            .validate()
            .is_err()
    );
}

/// Conversion reports progress, maps typed errors to plain messages,
/// cancels, and carries the channel index into the network's labels.
#[test]
fn sonata_convert_progress_cancel_channels_and_stats() {
    let dir = Scratch::new("convert");
    let cfg = aarnn_sonata::fixture::write(dir.path()).unwrap();
    let task = Task::new();
    let opts = sonata_ops::ConvertOptions {
        fidelity: sonata_ops::Fidelity::Fixed { depth: 1, morph: 0 },
        ..Default::default()
    };
    let c = sonata_ops::convert(&cfg, Some(dir.path()), &opts, &repo_embodiments(), &task).unwrap();
    assert!(c.summary.contains("hidden"));
    assert_eq!(task.snapshot().stage, "done");
    let snap: Value = serde_json::from_str(&c.snapshot_json).unwrap();
    let (ix, per_node) =
        sonata_ops::channels_from_labels(&snap["connectome_labels"]).expect("channel index");
    assert!(!ix.mechanisms.is_empty());
    assert!(per_node.iter().any(Option::is_some));
    let rep = channels::report(&ix);
    assert!(
        rep.warnings
            .iter()
            .any(|w| w.severity == channels::Severity::Missing && w.text.contains("Kdr_fly")),
        "{:?}",
        rep.warnings
    );
    assert!(rep.execution.contains("D1"));
    let fly = rep
        .models
        .iter()
        .find(|m| m.template.as_deref() == Some("hoc:fly_ais_stub"))
        .expect("fly model");
    let axonal = fly
        .section_lists
        .iter()
        .find(|s| s.section_list == "axonal")
        .unwrap();
    assert!(axonal.mechanisms.contains(&"NaT_fly".to_string()));

    // Cancelled before it starts: the typed error becomes a plain message.
    let t2 = Task::new();
    t2.request_cancel();
    let e = sonata_ops::convert(&cfg, None, &opts, &repo_embodiments(), &t2).unwrap_err();
    assert!(e.starts_with("Cancelled"), "{e}");
    // Outside the library root.
    let other = Scratch::new("other");
    let e = sonata_ops::convert(
        &cfg,
        Some(other.path()),
        &opts,
        &repo_embodiments(),
        &Task::new(),
    )
    .unwrap_err();
    assert!(e.contains("outside the library"), "{e}");
    // The planned tier is refused before anything is read.
    let bad = sonata_ops::ConvertOptions {
        fidelity: sonata_ops::Fidelity::Fixed { depth: 4, morph: 0 },
        ..Default::default()
    };
    assert!(sonata_ops::convert(&cfg, None, &bad, &repo_embodiments(), &Task::new()).is_err());

    // Streamed edge statistics and stored morphometrics.
    let pops = sonata_ops::edge_populations(&cfg).unwrap();
    assert!(!pops.is_empty());
    let st = sonata_ops::edge_stats(&cfg, Some(&pops[0].name), &[], &Task::new()).unwrap();
    assert_eq!(st.rows, pops[0].rows);
    let store = sonata_ops::load_cells(&cfg, Some(dir.path()), &Task::new()).unwrap();
    let rows = sonata_ops::morph_rows(&store);
    assert!(!rows.is_empty());
    assert!(rows[0].metrics.sections > 0);
    assert!(sonata_ops::stored_morphology(&store, &rows[0].name).is_some());
    let ix2 = sonata_ops::channel_index(&store);
    assert_eq!(ix2.mechanisms.len(), ix.mechanisms.len());
}

/// A circuit bound to the hexapod gets the robot's channel labels, so the
/// Embody binding check matches channels by label.
#[test]
fn body_bound_conversion_matches_the_robot() {
    let dir = Scratch::new("body");
    let cfg = aarnn_sonata::fixture::write(dir.path()).unwrap();
    let emb = repo_embodiments();
    let opts = sonata_ops::ConvertOptions {
        fidelity: sonata_ops::Fidelity::Fixed { depth: 1, morph: 0 },
        body: Some("hexapod".into()),
        ..Default::default()
    };
    let c = sonata_ops::convert(&cfg, None, &opts, &emb, &Task::new()).unwrap();
    let snap: crate::runner::Snapshot = serde_json::from_str(&c.snapshot_json).unwrap();
    let labels: Value =
        serde_json::from_str::<Value>(&c.snapshot_json).unwrap()["connectome_labels"].clone();
    let table = super::network::node_table_from_snapshot(&snap, Some(&labels));
    let net = embody::network_io("fixture", &table);
    let bodies = embody::embodiments(&emb);
    let hex = bodies.iter().find(|b| b.id == "hexapod").unwrap();
    let mut check = embody::binding_check(&emb, hex, Engine::Mujoco, &net).unwrap();
    assert!(check.sensor_coverage.matched >= 34, "{}", check.summary);
    assert_eq!(check.motor_coverage.matched, 18);
    assert_eq!(check.portability.split(':').next(), Some("untested"));
    assert!(sonata_ops::body_binding(&emb, "../x").is_err());

    // The report is saved beside the network; Embody reads the cell
    // binding back from it, and the library scan skips it.
    let lib = Scratch::new("body-lib");
    let saved = sonata_ops::save_converted(
        Some(lib.path()),
        &cfg,
        &opts,
        &c.snapshot_json,
        Some(&c.report),
    )
    .unwrap();
    assert!(sonata_ops::report_path(&saved).exists());
    let cb = sonata_ops::cell_binding_of(&saved).expect("cell binding");
    assert_eq!(cb.profile, "hexapod");
    assert_eq!(cb.outputs, 18);
    assert!(cb.inputs >= 34);
    assert_eq!(
        cb.inputs_matched + cb.unmatched_inputs.len() as u64,
        cb.inputs,
        "{cb:?}"
    );
    cb.attach(&mut check);
    assert!(check.cell_binding.is_some());
    assert!(
        check.summary.contains("cells bound to"),
        "{}",
        check.summary
    );
    let entries = super::library::scan_dir(lib.path(), &super::library::ScanOptions::default());
    assert!(
        entries
            .iter()
            .all(|e| !e.path.as_deref().unwrap_or("").ends_with(".report.json")),
        "the report is not a library entry"
    );
}

fn cell() -> CellSpec {
    CellSpec::from_morphology(
        "m",
        canonical(NeuronTopology::Multipolar),
        "canonical",
        &TopologyHints::default(),
        "aarnn",
        "RS",
    )
}

#[test]
fn synapses_place_by_region_and_distance() {
    let m = canonical(NeuronTopology::Multipolar);
    let spec = synaptome::SynaptomeSpec {
        groups: vec![
            synaptome::SynapseGroup {
                name: "e".into(),
                kind: synaptome::SynKind::AmpaNmda,
                count: 300,
                region: synaptome::Region::Dendrites,
                min_um: 20.0,
                max_um: 120.0,
                weight_ns: 0.5,
                nmda_ratio: 0.5,
                drive: synaptome::Drive::Poisson {
                    rate_hz: 5.0,
                    start_ms: 0.0,
                    stop_ms: 1000.0,
                },
            },
            synaptome::SynapseGroup {
                name: "i".into(),
                kind: synaptome::SynKind::GabaA,
                count: 10,
                region: synaptome::Region::Soma,
                min_um: 0.0,
                max_um: 0.0,
                weight_ns: 1.0,
                nmda_ratio: 0.0,
                drive: synaptome::Drive::Volley {
                    time_ms: 50.0,
                    jitter_ms: 1.0,
                },
            },
        ],
        seed: 3,
        stp: true,
    };
    let a = synaptome::place(&m, &spec);
    assert_eq!(a, synaptome::place(&m, &spec), "seeded placement");
    let e: Vec<_> = a.synapses.iter().filter(|p| p.group == 0).collect();
    assert_eq!(e.len(), 300);
    for p in &e {
        assert!(p.path_um >= 19.9 && p.path_um <= 120.1, "{}", p.path_um);
        let s = &m.sections[p.section.unwrap()];
        assert!(s.section_type == 3 || s.section_type == 4);
    }
    assert!(
        a.synapses
            .iter()
            .filter(|p| p.group == 1)
            .all(|p| p.section.is_none())
    );
    // An empty window is reported, not an error.
    let mut far = spec.clone();
    far.groups[0].min_um = 1e5;
    far.groups[0].max_um = 2e5;
    assert!(!synaptome::place(&m, &far).notes.is_empty());
}

/// Excitatory background drives a silent cell to fire; adding strong
/// inhibition lowers its rate. Both at tier 0 and with compartments.
#[test]
fn synaptic_drive_excites_and_inhibition_quiets() {
    let c = cell();
    let cancel = AtomicBool::new(false);
    let values = |exc: f64, inh: f64| {
        let mut v = form::default_values(&form::single_neuron_form());
        v["stimulus"]["variant"] = json!("step");
        v["stimulus"]["amp_na"] = json!(0.0);
        v["stimulus"]["delay_ms"] = json!(10.0);
        v["stimulus"]["duration_ms"] = json!(400.0);
        v["stimulus"]["total_ms"] = json!(500.0);
        v["synapses"]["variant"] = json!("poisson");
        v["synapses"]["exc_count"] = json!(exc);
        v["synapses"]["exc_rate_hz"] = json!(20.0);
        v["synapses"]["exc_weight_ns"] = json!(2.0);
        v["synapses"]["inh_count"] = json!(inh);
        v["synapses"]["inh_rate_hz"] = json!(40.0);
        v["synapses"]["inh_weight_ns"] = json!(8.0);
        v["synapses"]["inh_region"] = json!("soma");
        v
    };
    for tier in [0u8, 1] {
        let run = |v: Value| {
            let mut req = form::sim_request(&v).unwrap();
            req.tier = TierRequest::Fixed(tier);
            simulate(&c, &req, &cancel).unwrap()
        };
        let quiet = run(values(0.0, 0.0));
        assert_eq!(quiet.sweeps[0].features.spike_count, 0, "tier {tier}");
        let driven = run(values(400.0, 0.0));
        let n_exc = driven.sweeps[0].features.spike_count;
        assert!(n_exc > 0, "tier {tier}: no spikes from excitation");
        assert!(driven.synapses.as_ref().unwrap().synapses.len() >= 400);
        let damped = run(values(400.0, 200.0));
        assert!(
            damped.sweeps[0].features.spike_count < n_exc,
            "tier {tier}: inhibition did not lower the rate"
        );
    }
}

#[test]
fn campaign_grid_coupled_run_and_summary() {
    let schema = campaign::campaign_form();
    let mut v = form::default_values(&schema);
    v["stimulus"]["variant"] = json!("step");
    v["stimulus"]["amp_na"] = json!([0.0, 0.5, 1.0]);
    v["stimulus"]["total_ms"] = json!(300.0);
    v["stimulus"]["duration_ms"] = json!(200.0);
    v["stimulus"]["delay_ms"] = json!(20.0);
    v["initialize"]["holding_na"] = json!([0.0, 0.05]);
    let (axes, grid) = campaign::expand(&schema, &v, campaign::ScanMode::Grid, 100).unwrap();
    assert_eq!(axes.len(), 2);
    assert_eq!(grid.len(), 6);
    // Last axis fastest.
    assert_eq!(grid[0].at[0], grid[1].at[0]);
    assert_ne!(grid[0].at[1], grid[1].at[1]);
    let e = campaign::expand(&schema, &v, campaign::ScanMode::Coupled, 100).unwrap_err();
    assert!(e.contains("coupled"), "{e}");
    v["initialize"]["holding_na"] = json!([0.0, 0.05, 0.1]);
    let (_, zip) = campaign::expand(&schema, &v, campaign::ScanMode::Coupled, 100).unwrap();
    assert_eq!(zip.len(), 3);
    assert!(
        zip[2].at.contains(&0.1) && zip[2].at.contains(&1.0),
        "{:?}",
        zip[2].at
    );
    assert!(campaign::expand(&schema, &v, campaign::ScanMode::Grid, 4).is_err());

    v["initialize"]["holding_na"] = json!(0.0);
    let (axes, coords) = campaign::expand(&schema, &v, campaign::ScanMode::Grid, 100).unwrap();
    let task = Task::new();
    let r = campaign::run(
        "fI",
        &cell(),
        axes,
        coords,
        campaign::ScanMode::Grid,
        "mean_frequency_hz",
        Some(1e8),
        &task,
    );
    assert_eq!(r.rows.len(), 3);
    assert_eq!(task.snapshot().done, 3);
    let s = campaign::summary(&r, "spike_count", 0, None);
    assert_eq!(s.len(), 1);
    assert_eq!(s[0].points.len(), 3);
    assert!(s[0].points[2][1] >= s[0].points[0][1], "f-I rises");
    let csv = campaign::csv(&r);
    assert!(csv.starts_with("index,label,amp_na,mean_frequency_hz"));
    assert_eq!(csv.lines().count(), 4);

    // Cancelled: rows are kept, marked.
    let t2 = Task::new();
    t2.request_cancel();
    let (axes, coords) = campaign::expand(&schema, &v, campaign::ScanMode::Grid, 100).unwrap();
    let r2 = campaign::run(
        "x",
        &cell(),
        axes,
        coords,
        campaign::ScanMode::Grid,
        "spike_count",
        None,
        &t2,
    );
    assert!(r2.cancelled);
    assert!(r2.rows.iter().all(|r| r.error.is_some()));
}

/// The campaign and Embody forms take proposals through the same diff hook.
#[test]
fn campaign_and_embody_forms_diff() {
    let schema = campaign::campaign_form();
    let mut cur = form::default_values(&schema);
    // The step protocol has the amplitude field (the default e-code
    // family scans its own list).
    cur["stimulus"]["variant"] = json!("step");
    let mut prop = cur.clone();
    prop["campaign"]["mode"] = json!("coupled");
    prop["stimulus"]["amp_na"] = json!([0.1, 0.2]);
    let d = form::diff(&schema, &cur, &prop);
    assert_eq!(d.len(), 2, "{d:?}");
    let applied = form::apply_changes(&cur, &d[..1]);
    assert_eq!(applied["campaign"]["mode"], json!("coupled"));

    let bodies = embody::embodiments(&repo_embodiments());
    let ef = launch::embody_form(&bodies);
    let cur = form::default_values(&ef);
    let mut prop = cur.clone();
    prop["embody"]["engine"] = json!("webots");
    prop["embody"]["mode"] = json!("lockstep");
    prop["embody"]["steps"] = json!(5000);
    let d = form::diff(&ef, &cur, &prop);
    assert_eq!(d.len(), 3);
    let o = launch::options_from(&form::apply_changes(&cur, &d));
    assert_eq!(o.mode, launch::Mode::Lockstep);
    assert_eq!(o.steps, 5000);
}

fn entry(name: &str, species: &str, regions: &[(&str, u64)]) -> LibraryEntry {
    LibraryEntry {
        id: name.into(),
        kind: None,
        name: name.into(),
        source: "library".into(),
        path: Some(name.into()),
        bytes: 0,
        modified_unix: None,
        species: Some(species.into()),
        neurons: None,
        connections: None,
        regions: regions.iter().map(|(r, n)| (r.to_string(), *n)).collect(),
        cell_types: BTreeMap::new(),
        etypes: BTreeMap::new(),
        topology: BTreeMap::new(),
        licence: None,
        attribution: None,
        provenance: None,
        detail: Value::Null,
        error: None,
        io: None,
    }
}

#[test]
fn atlas_from_hierarchy_and_from_names() {
    let a = entry("a", "Mus musculus", &[("SSp-ll@left", 10), ("VISp5", 4)]);
    let b = entry("b", "Mus musculus", &[("CA1", 7)]);
    let c = entry("c", "Drosophila melanogaster", &[("brain/MB/KC", 3)]);
    let entries = vec![&a, &b, &c];
    // From names: species roots, path names split.
    let t = atlas::build(&entries, None);
    assert_eq!(t.roots.len(), 2);
    let fly = t
        .roots
        .iter()
        .find(|&&r| t.nodes[r].name.starts_with("Drosophila"))
        .copied()
        .unwrap();
    assert_eq!(t.nodes[fly].entries, 1);
    assert_eq!(t.nodes[fly].cells, 3);
    let mb = t.nodes.iter().position(|n| n.name == "MB").unwrap();
    let keys = atlas::subtree_keys(&t, mb);
    assert!(atlas::entry_in(&c, &keys));
    assert!(!atlas::entry_in(&a, &keys));

    // From a local structure graph.
    let dir = Scratch::new("atlas");
    std::fs::create_dir_all(dir.path().join("atlas")).unwrap();
    std::fs::write(
        dir.path().join("atlas/mouse.json"),
        json!({"msg": [{"id": 997, "acronym": "root", "name": "root", "children": [
            {"id": 688, "acronym": "CTX", "name": "Cerebral cortex", "children": [
                {"id": 322, "acronym": "SSp", "name": "Primary somatosensory area", "children": [
                    {"id": 337, "acronym": "SSp-ll", "name": "lower limb", "children": []}]},
                {"id": 385, "acronym": "VISp", "name": "Primary visual area", "children": [
                    {"id": 33, "acronym": "VISp5", "name": "Primary visual area, layer 5", "children": []}]}]},
            {"id": 1089, "acronym": "HPF", "name": "Hippocampal formation", "children": [
                {"id": 382, "acronym": "CA1", "name": "Field CA1", "children": []}]}]}]})
        .to_string(),
    )
    .unwrap();
    let h = atlas::load_hierarchy(dir.path()).expect("hierarchy");
    assert!(h.0.ends_with("mouse.json"));
    let t = atlas::build(&entries, Some(h));
    let ctx = atlas::find(&t, "688").unwrap();
    assert_eq!(t.nodes[ctx].entries, 1, "a only");
    assert_eq!(t.nodes[ctx].cells, 14);
    let root = atlas::find(&t, "997").unwrap();
    assert_eq!(t.nodes[root].entries, 2);
    assert!(t.unplaced.contains_key("brain/MB/KC"));
    let keys = atlas::subtree_keys(&t, ctx);
    assert!(atlas::entry_in(&a, &keys) && !atlas::entry_in(&b, &keys));
}

fn net_io(sensory: &[&str], outputs: &[&str]) -> NetworkIo {
    NetworkIo {
        name: "n".into(),
        sensory: sensory.iter().map(|s| Some(s.to_string())).collect(),
        outputs: outputs.iter().map(|s| Some(s.to_string())).collect(),
        dt_ms: Some(1.0),
        pinned_io_digest: None,
    }
}

#[test]
fn launch_bindings_plan_refusals_and_trace() {
    let record = json!({"digest": "m", "controller_transfer": "ok",
        "io": {"digest": "io", "dt_us": 2000, "sensory_base": 4096, "output_base": 16384,
               "sensors": [{"name": "a"}, {"name": "b"}, {"name": "h", "group": "hearing"}],
               "neural_sensory_names": ["A", "B", "H"],
               "output_names": ["o1", "o2"]}});
    // Network order differs from the body's; the optional group is left out.
    let (bound, outs) =
        launch::bound_channels(&record, &net_io(&["B", "A"], &["o1", "o2"])).unwrap();
    assert_eq!(bound, vec!["b", "a"]);
    assert_eq!(outs, vec!["o1", "o2"]);
    assert!(
        launch::bound_channels(&record, &net_io(&["A"], &["o1", "o2"])).is_err(),
        "core sensor b unbound"
    );
    assert!(
        launch::bound_channels(&record, &net_io(&["A", "B"], &["o2", "o1"])).is_err(),
        "outputs out of order"
    );
    assert!(launch::bound_channels(&record, &net_io(&["A", "B", "X"], &["o1", "o2"])).is_err());

    assert!(
        launch::refusal(Engine::FreenoveHexapod)
            .unwrap()
            .contains("arming")
    );
    assert!(launch::refusal(Engine::Unreal).is_some());
    assert!(launch::refusal(Engine::Mujoco).is_none());

    // A plan with stand-in tools writes the contract and bindings and
    // starts brain then body; nothing is spawned here.
    let dir = Scratch::new("launch");
    let emb = dir.path().join("sim/content/embodiments");
    std::fs::create_dir_all(emb.join("generated")).unwrap();
    std::fs::write(emb.join("generated/bot.json"), record.to_string()).unwrap();
    let body = embody::Embodiment {
        id: "bot".into(),
        aliases: vec![],
        sensory: 3,
        output: 2,
        legacy: false,
        record: Some("generated/bot.json".into()),
        engines: vec![],
    };
    let net = net_io(&["A", "B"], &["o1", "o2"]);
    let check = embody::binding_check(&emb, &body, Engine::Mujoco, &net).unwrap();
    assert!(check.bindable, "{:?}", check.problems);
    let tools = launch::Tools {
        repo: dir.path().into(),
        mujoco: Some("/bin/true".into()),
        nn_tcp_server: Some("/bin/true".into()),
        bridge: Some("/bin/true".into()),
        python: "python3".into(),
        webots_script: Some(dir.path().join("run_webots_embodiment.py")),
        missing: vec![],
    };
    let session = dir.path().join("s");
    let p = launch::plan(
        &emb,
        &session,
        &body,
        Engine::Mujoco,
        &check,
        &net,
        launch::Brain::Snapshot(dir.path().join("net.json")),
        launch::Options {
            mode: launch::Mode::Lockstep,
            steps: 1000,
            trace_every: 1,
        },
        &tools,
    )
    .unwrap();
    assert_eq!(p.steps.len(), 2);
    assert!(p.steps[1].args.contains(&"--lockstep".to_string()));
    let contract: Value = serde_json::from_str(&p.files[0].1).unwrap();
    assert_eq!(contract["s_names"], json!(["a", "b"]));
    assert_eq!(contract["sensory_base"], json!(4096));
    let bindings: Value = serde_json::from_str(&p.files[1].1).unwrap();
    assert_eq!(bindings["bot_0"]["port"], json!(p.port));
    assert_eq!(bindings["bot_0"]["sensor_names"], json!(["a", "b"]));
    assert!(p.portability.starts_with("untested"));
    // Lock-step needs a budget; the real robot is refused.
    assert!(
        launch::plan(
            &emb,
            &session,
            &body,
            Engine::Mujoco,
            &check,
            &net,
            launch::Brain::Ipc("/tmp/x.nn".into()),
            launch::Options {
                mode: launch::Mode::Lockstep,
                steps: 0,
                trace_every: 1
            },
            &tools
        )
        .is_err()
    );
    assert!(
        launch::plan(
            &emb,
            &session,
            &body,
            Engine::FreenoveHexapod,
            &check,
            &net,
            launch::Brain::Ipc("/tmp/x.nn".into()),
            launch::Options::default(),
            &tools
        )
        .is_err()
    );

    // The trace is read as it grows, partial lines included.
    let tdir = dir.path().join("trace");
    std::fs::create_dir_all(&tdir).unwrap();
    let f = tdir.join("bot_0.jsonl");
    let line = |s: u64| {
        json!({"step": s, "time_s": s as f64 * 0.002, "body_xyz": [[0.0, 0.0, 0.1], [0.1, 0.0, 0.1]],
               "sensors": [0.5, 0.25], "motor_rates": [1.0, 0.0]})
        .to_string()
    };
    std::fs::write(&f, format!("{}\n{}", line(1), &line(2)[..10])).unwrap();
    let mut tail = launch::TraceTail::new(tdir.clone());
    tail.poll();
    assert_eq!(tail.frames.len(), 1);
    std::fs::write(&f, format!("{}\n{}\n", line(1), line(2))).unwrap();
    tail.poll();
    assert_eq!(tail.frames.len(), 2);
    assert_eq!(tail.frames[1].step, 2);
    assert_eq!(tail.frames[1].bodies.len(), 2);
    assert_eq!(tail.frames[1].motors, vec![1.0, 0.0]);
}

#[test]
fn loose_nmodl_files_index() {
    let ix = channels::index_of_mod_files(&[
        (
            "kdr.mod".into(),
            "NEURON {\n SUFFIX kdr\n USEION k READ ek WRITE ik\n RANGE gbar\n}\nPARAMETER {\n gbar = 0.01 (S/cm2)\n}\nBREAKPOINT { }\n".into(),
        ),
        ("junk.mod".into(), "COMMENT nothing ENDCOMMENT\n".into()),
    ]);
    assert_eq!(ix.mechanisms.len(), 1);
    assert_eq!(ix.gaps.len(), 1);
    let r = channels::report(&ix);
    let k = &r.mechanisms[0];
    assert_eq!(k.name, "kdr");
    assert_eq!(k.ions[0].ion, "k");
    assert!(k.ions[0].write.contains(&"ik".to_string()));
    assert_eq!(k.parameters[0].unit.as_deref(), Some("S/cm2"));
}
