// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The stable-sparse backend: backend selection, unsupported features,
//! equivalence with the complete-fabric reference executor and with the
//! dense runner on relay networks, lesions, silencing, probes and
//! partition independence. Run optimised:
//! `cargo test --release -p aarnn-explorer --test stable_backend`.

use aarnn_explorer::author::exact_spiking;
use aarnn_explorer::error::ExplorerError;
use aarnn_explorer::exec::{self, RunOutput, RunSpec, Silence};
use aarnn_explorer::lesion::{self, Action, Intervention, Selection};
use aarnn_explorer::model::{self, BackendChoice, ExecBackend};
use aarnn_explorer::stable_exec::{StableOptions, StableProgram};
use serde_json::{Value, json};

/// A sparse document with AARNN cell types (dense backend) and stable
/// parameters (stable backend). Edges: (pre, post, weight, delay).
fn doc(
    sensory: &[&str],
    hidden: &[&str],
    outputs: &[&str],
    edges: &[(&str, &str, f64, u32)],
    stable: Option<Value>,
) -> Value {
    let mut neurons = Vec::new();
    for s in sensory {
        neurons.push(json!({"id": s, "role": "sensory", "type": "", "region": "sensory"}));
    }
    for h in hidden {
        neurons.push(json!({"id": h, "role": "hidden", "type": "Exc", "region": "core"}));
    }
    for o in outputs {
        neurons.push(json!({"id": o, "role": "output", "type": "Exc", "region": "motor"}));
    }
    let edges: Vec<Value> = edges
        .iter()
        .map(|(a, b, w, d)| json!({"pre": a, "post": b, "weight": w, "class": "chemical", "delay_ticks": d}))
        .collect();
    let mut dynamics = json!({
        "cell_types": {"Exc": exact_spiking()},
        "weight_conversion": "explicit-weight",
        "assumption_version": "stable-backend-test-v1",
    });
    if let Some(s) = stable {
        dynamics["stable"] = s;
    }
    json!({
        "schema": "aarnn-explorer-sparse-v1",
        "dataset": {"name": "stable-backend-test", "version": "1", "specimen": "synthetic",
                     "coverage": "complete (authored)", "licence": "MIT (project-authored)"},
        "units": {"weight": "aarnn-native", "delay": "ticks"},
        "neurons": neurons,
        "edges": edges,
        "dynamics": dynamics,
    })
}

fn stable_decl(threshold: f64) -> Value {
    json!({"model": "stable-integrate-fire-v1", "charge_quantum": 4.0, "default_threshold": threshold})
}

fn spec(frames: Vec<Vec<f32>>, record: bool) -> RunSpec {
    RunSpec {
        seed: 11,
        frames,
        background_p: 0.03,
        noise_seed: 99,
        record_events: record,
        graded_events: false,
        plasticity_policy: "frozen".into(),
        silence: Vec::new(),
    }
}

fn frames(n: usize, channels: usize, seed: u64) -> Vec<Vec<f32>> {
    let mut rng = fastrand::Rng::with_seed(seed);
    (0..n)
        .map(|_| {
            (0..channels)
                .map(|_| match rng.u8(..6) {
                    0 => 1.0,
                    1 => 0.5,
                    2 => 0.3,
                    _ => 0.0,
                })
                .collect()
        })
        .collect()
}

fn stable_import(d: &Value) -> (model::Topology, Value) {
    let imported =
        model::from_sparse_select(&d.to_string(), 10_000, 100_000, BackendChoice::StableSparse)
            .unwrap();
    assert_eq!(imported.backend, Some(ExecBackend::StableSparse));
    (imported.topology, imported.executable.unwrap())
}

fn same_run(a: &RunOutput, b: &RunOutput) {
    assert_eq!(a.output_series, b.output_series);
    assert_eq!(a.events, b.events);
    assert_eq!(a.digest, b.digest);
    assert_eq!(a.events_digest, b.events_digest);
    assert_eq!(a.hidden_spikes, b.hidden_spikes);
    assert_eq!(a.committed_transitions, b.committed_transitions);
}

/// A random network with excitation, inhibition, zero-delay microsteps,
/// multapses and delays up to three ticks.
fn random_doc(seed: u64) -> Value {
    let mut rng = fastrand::Rng::with_seed(seed);
    let s = ["s0", "s1", "s2"];
    let h: Vec<String> = (0..rng.usize(3..14)).map(|i| format!("h{i}")).collect();
    let o = ["o0", "o1"];
    let mut edges = Vec::new();
    for _ in 0..rng.usize(4..40) {
        let pre: String = if rng.bool() {
            s[rng.usize(..s.len())].into()
        } else {
            h[rng.usize(..h.len())].clone()
        };
        let post: String = if rng.u8(..3) == 0 {
            o[rng.usize(..o.len())].into()
        } else {
            h[rng.usize(..h.len())].clone()
        };
        let w = [2.0, 1.0, 0.75, -0.5, -1.25, 1.5][rng.usize(..6)];
        edges.push((pre, post, w, [0u32, 0, 1, 2, 3][rng.usize(..5)]));
    }
    let hs: Vec<&str> = h.iter().map(String::as_str).collect();
    let es: Vec<(&str, &str, f64, u32)> = edges
        .iter()
        .map(|(a, b, w, d)| (a.as_str(), b.as_str(), *w, *d))
        .collect();
    let mut d = doc(&s, &hs, &o, &es, Some(stable_decl(1.0)));
    d["dynamics"]["stable"]["thresholds"] = json!({"Exc": 1.5});
    d
}

#[test]
fn stable_backend_matches_the_reference_executor_trial_for_trial() {
    let mut fired = 0;
    for seed in 0..40 {
        let d = random_doc(seed);
        let (topo, executable) = stable_import(&d);
        let (_, decl) = model::stable_source(&executable).unwrap();
        let program = StableProgram::compile(
            &topo,
            &decl,
            &StableOptions {
                shards: 3,
                keep_reference: true,
                ..Default::default()
            },
        )
        .unwrap();
        let f = frames(40, 3, seed);
        let run = spec(f.clone(), true);
        let sparse = program
            .run_with(&run, f.len(), &mut |i, _| f[i].clone())
            .unwrap();
        let reference = program
            .run_reference(&run, f.len(), &mut |i, _| f[i].clone())
            .unwrap();
        same_run(&sparse, &reference);
        fired += sparse.hidden_spikes;
    }
    assert!(fired > 100, "the random networks barely fired ({fired})");
}

#[test]
fn partition_and_observation_do_not_change_trials() {
    for seed in 50..60 {
        let d = random_doc(seed);
        let (topo, executable) = stable_import(&d);
        let (_, decl) = model::stable_source(&executable).unwrap();
        let f = frames(30, 3, seed);
        let runs: Vec<RunOutput> = [1u32, 4, 9]
            .iter()
            .map(|&shards| {
                StableProgram::compile(
                    &topo,
                    &decl,
                    &StableOptions {
                        shards,
                        ..Default::default()
                    },
                )
                .unwrap()
                .run_with(&spec(f.clone(), true), f.len(), &mut |i, _| f[i].clone())
                .unwrap()
            })
            .collect();
        same_run(&runs[0], &runs[1]);
        same_run(&runs[0], &runs[2]);
        // Recording and probing do not change the outputs.
        let net = exec::prepare(&executable).unwrap();
        let quiet = net
            .run_with(&spec(f.clone(), false), f.len(), &mut |i, _| f[i].clone())
            .unwrap();
        let probed = net
            .run_probed(
                &spec(f.clone(), true),
                f.len(),
                &mut |i, _| f[i].clone(),
                &[0, 1],
            )
            .unwrap();
        assert_eq!(quiet.digest, runs[0].digest);
        assert_eq!(probed.digest, runs[0].digest);
        let rows = probed.probe_series.unwrap();
        assert_eq!(rows.len() as u64, probed.ticks);
        assert!(
            rows.iter()
                .all(|r| r.len() == 2 && r.iter().all(|x| x.is_finite()))
        );
        assert!(quiet.events.is_empty());
        assert_eq!(quiet.backend.as_deref(), Some("stable-sparse"));
    }
}

/// Relay networks (every input suprathreshold, no inhibition meeting
/// excitation in one tag) with the dense runner's stage delays, on which the
/// two neuron models coincide. Measured tolerance (S-SW-002 in
/// `docs/execplans/sparse-whole-brain-execution.md`): the outputs are equal
/// tick for tick when each relay's inputs are at least 25 frames (50 ms)
/// apart. Closer inputs diverge, because the dense Izhikevich relay's
/// recovery variable lengthens its latency (and can drop a spike) for about
/// 50 ms after a spike, while the stable kernel is refractory for one tick.
fn relay_doc() -> Value {
    let e = |a, b, d| (a, b, 16.0, d);
    doc(
        &["A", "SL", "SR", "C"],
        &[
            "G1a", "G1b", "G2a", "G2b", "TL", "TL2", "TR", "D1", "D2", "M",
        ],
        &["O_go", "OL", "OR", "O_c"],
        &[
            e("A", "G1a", 0),
            e("A", "G1b", 0),
            e("G1a", "G2a", 1),
            e("G1b", "G2b", 1),
            e("G2a", "O_go", 0),
            e("G2b", "O_go", 0),
            e("SL", "TL", 0),
            e("SL", "TL2", 0),
            e("TL", "OL", 0),
            e("TL2", "OL", 0),
            e("SR", "TR", 0),
            e("TR", "OR", 0),
            e("A", "D1", 0),
            e("D1", "D2", 1),
            e("C", "M", 0),
            e("M", "O_c", 0),
        ],
        Some(stable_decl(8.0)),
    )
}

/// Pulse trains: each channel pulses with random gaps drawn from `gap`
/// frames.
fn pulses(seed: u64, frames: usize, channels: usize, gap: std::ops::Range<usize>) -> Vec<Vec<f32>> {
    let mut rng = fastrand::Rng::with_seed(seed);
    let mut out = vec![vec![0.0f32; channels]; frames];
    for c in 0..channels {
        let mut f = rng.usize(0..gap.end);
        while f < frames {
            out[f][c] = 1.0;
            f += rng.usize(gap.clone());
        }
    }
    out
}

#[test]
fn relay_networks_match_the_dense_runner() {
    let d = relay_doc();
    let dense = model::from_sparse_select(&d.to_string(), 10_000, 100_000, BackendChoice::Dense)
        .unwrap()
        .executable
        .unwrap();
    let (_, stable) = stable_import(&d);
    let run = |net: &Value, f: &[Vec<f32>]| {
        let mut s = spec(f.to_vec(), false);
        s.background_p = 0.0;
        exec::run(net, &s).unwrap()
    };
    let mut compared = 0.0f32;
    for seed in 0..6 {
        // Inputs at least 50 ms apart per channel: equal tick for tick.
        let f = pulses(seed, 400, 4, 25..45);
        let (a, b) = (run(&dense, &f), run(&stable, &f));
        assert_eq!(a.output_series, b.output_series, "seed {seed}");
        assert_eq!(a.digest, b.digest);
        compared += a.output_series.iter().flatten().sum::<f32>();
    }
    assert!(
        compared > 100.0,
        "too few output spikes compared ({compared})"
    );
    // Closed loop: the input depends on the previous frame's outputs.
    let closed = |net: &Value| {
        let mut s = spec(Vec::new(), false);
        s.background_p = 0.0;
        exec::run_with(net, &s, 300, &mut |f, last| {
            let go = if f % 30 == 0 { 1.0 } else { 0.0 };
            // Steer left only when the left output was silent.
            let left = last.get(1).copied().unwrap_or(0.0) == 0.0 && f % 37 == 5;
            vec![go, if left { 1.0 } else { 0.0 }, 0.0, 0.0]
        })
        .unwrap()
    };
    let (a, b) = (closed(&dense), closed(&stable));
    assert_eq!(a.output_series, b.output_series);
    assert!(a.output_series.iter().flatten().sum::<f32>() > 5.0);
}

#[test]
fn backend_selection_and_unsupported_features_are_explicit() {
    let e = [("A", "H", 2.0, 0u32), ("H", "O", 2.0, 0)];
    let both = doc(&["A"], &["H"], &["O"], &e, Some(stable_decl(1.0)));
    let dense_only = doc(&["A"], &["H"], &["O"], &e, None);
    let choose = |d: &Value, c| {
        model::from_sparse_select(&d.to_string(), 10_000, 100_000, c).map(|i| i.backend)
    };
    // Small and declared for both: auto keeps the dense runner.
    assert_eq!(
        choose(&both, BackendChoice::Auto).unwrap(),
        Some(ExecBackend::Dense)
    );
    assert_eq!(
        choose(&both, BackendChoice::StableSparse).unwrap(),
        Some(ExecBackend::StableSparse)
    );
    // No stable declaration: never substituted.
    assert!(matches!(
        choose(&dense_only, BackendChoice::StableSparse),
        Err(ExplorerError::Unsupported(_))
    ));
    // Stable only: auto chooses it; dense compilation reports the missing
    // AARNN types.
    let mut stable_only = both.clone();
    stable_only["dynamics"]["cell_types"] = json!({});
    assert_eq!(
        choose(&stable_only, BackendChoice::Auto).unwrap(),
        Some(ExecBackend::StableSparse)
    );
    assert!(choose(&stable_only, BackendChoice::Dense).is_err());
    // Above the dense limit: auto chooses stable-sparse, dense is refused
    // before any allocation.
    let hidden: Vec<String> = (0..8300).map(|i| format!("h{i}")).collect();
    let hs: Vec<&str> = hidden.iter().map(String::as_str).collect();
    let big = doc(
        &["A"],
        &hs,
        &["O"],
        &[("A", "h0", 2.0, 0), ("h0", "O", 2.0, 0)],
        Some(stable_decl(1.0)),
    );
    assert_eq!(
        choose(&big, BackendChoice::Auto).unwrap(),
        Some(ExecBackend::StableSparse)
    );
    assert!(matches!(
        choose(&big, BackendChoice::Dense),
        Err(ExplorerError::Budget(_))
    ));
    let mut big_dense_only = big.clone();
    big_dense_only["dynamics"]
        .as_object_mut()
        .unwrap()
        .remove("stable");
    let imported = model::from_sparse_select(
        &big_dense_only.to_string(),
        10_000,
        100_000,
        BackendChoice::Auto,
    )
    .unwrap();
    assert_eq!(imported.backend, None);
    assert!(
        imported
            .topology
            .limitations
            .iter()
            .any(|l| l.contains("not executable"))
    );
    // Gap junctions, unknown models and plasticity are reported.
    let mut gap = both.clone();
    gap["edges"].as_array_mut().unwrap().push(
        json!({"pre": "H", "post": "H", "weight": 1.0, "class": "electrical", "delay_ticks": 0}),
    );
    assert!(matches!(
        choose(&gap, BackendChoice::StableSparse),
        Err(ExplorerError::Unsupported(_))
    ));
    let mut model_name = both.clone();
    model_name["dynamics"]["stable"]["model"] = json!("lif-v9");
    assert!(matches!(
        choose(&model_name, BackendChoice::StableSparse),
        Err(ExplorerError::Unsupported(_))
    ));
    let mut plastic = both.clone();
    plastic["dynamics"]["net_overrides"] = json!({"aarnn_plasticity_enabled": true});
    let (_, executable) = stable_import(&plastic);
    let mut s = spec(vec![vec![1.0]; 4], false);
    s.plasticity_policy = "source".into();
    assert!(matches!(
        exec::run(&executable, &s),
        Err(ExplorerError::Unsupported(_))
    ));
    s.plasticity_policy = "frozen".into();
    assert!(exec::run(&executable, &s).is_ok());
}

#[test]
fn lesions_silencing_and_lowering_act_on_the_sparse_document() {
    let d = relay_doc();
    let (topo, executable) = stable_import(&d);
    let f: Vec<Vec<f32>> = (0..60)
        .map(|i| vec![if i % 6 == 0 { 1.0 } else { 0.0 }, 0.0, 0.0, 0.0])
        .collect();
    let mut s = spec(f.clone(), true);
    s.background_p = 0.0;
    let go = |out: &RunOutput| out.output_series.iter().map(|r| r[0]).sum::<f32>();
    let intact = exec::run(&executable, &s).unwrap();
    assert!(go(&intact) > 0.0);
    let ablate = |ids: &[&str]| {
        let iv = Intervention {
            id: "ablate".into(),
            selection: Selection::Neurons {
                ids: ids.iter().map(|x| x.to_string()).collect(),
            },
            action: Action::NeuronAblation,
        };
        let (lesioned, applied) =
            lesion::apply(&topo, &executable, &[iv], &Default::default()).unwrap();
        assert_eq!(applied[0].classification, "structural-mask");
        exec::run(&lesioned, &s).unwrap()
    };
    // The go pathway is redundant: one chain suffices, both are needed to fail.
    assert_eq!(go(&ablate(&["G1a"])), go(&intact));
    assert_eq!(go(&ablate(&["G1a", "G1b"])), 0.0);
    // Physical lowering of the dead-end branch keeps the outputs and shrinks
    // the stored network.
    let (low, mapping) = lesion::lower(
        &topo,
        &executable,
        &["D1".to_string(), "D2".to_string()],
        &[],
        &Default::default(),
    )
    .unwrap();
    assert_eq!(mapping.retired_neurons, vec!["D1", "D2"]);
    let lowered = exec::run(&low, &s).unwrap();
    assert_eq!(lowered.output_series, intact.output_series);
    let (c0, c1) = (lesion::cost(&executable), lesion::cost(&low));
    assert!(
        c1.hidden < c0.hidden && c1.synapses < c0.synapses && c1.memory_bytes < c0.memory_bytes
    );
    let low_topo = model::topology_of_executable(&low).unwrap();
    assert_eq!(low_topo.count(model::Role::Hidden), 8);
    // Silencing both go chains for ticks 20-50 removes exactly the go
    // responses of the G1 spikes fired in that window. A drives G1 at the
    // even tick 2f of frame f; the response reaches O_go at 2f + 1 (delay 1
    // to G2, then 0), inside the same frame.
    let g1a = topo.neurons.iter().find(|n| n.id == "G1a").unwrap().dense;
    let g1b = topo.neurons.iter().find(|n| n.id == "G1b").unwrap().dense;
    let mut silenced = s.clone();
    silenced.silence = vec![
        Silence {
            hidden: g1a,
            start_tick: 20,
            end_tick: 50,
        },
        Silence {
            hidden: g1b,
            start_tick: 20,
            end_tick: 50,
        },
    ];
    let quiet = exec::run(&executable, &silenced).unwrap();
    for (f, (a, b)) in intact
        .output_series
        .iter()
        .zip(&quiet.output_series)
        .enumerate()
    {
        if (10..25).contains(&f) {
            assert_eq!(b[0], 0.0, "frame {f}");
        } else {
            assert_eq!(a[0], b[0], "frame {f}");
        }
    }
    assert!(go(&quiet) < go(&intact));
}
