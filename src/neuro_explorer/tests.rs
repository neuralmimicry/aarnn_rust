// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.

use std::sync::atomic::AtomicBool;

use serde_json::json;

use super::analytics::{AnalyticsOptions, Grouping, analyse_snapshot, drill_down_chunked};
use super::library::{EntryKind, LibraryFilter, facets, filter, parse_nmodl_header, scan_dir};
use super::morph::{NeuronTopology, TopologyHints, analyse, canonical, compare, morphometrics};
use super::network::{MatrixKind, Population, node_table_from_snapshot, snapshot_matrices};
use super::single_neuron::{CellSpec, Family, Protocol, SimRequest, Site, TierRequest, simulate};
use crate::runner::{Matrix2, Snapshot};

fn mat(rows: usize, cols: usize, f: impl Fn(usize, usize) -> f64) -> Matrix2 {
    let mut data = Vec::with_capacity(rows * cols);
    for r in 0..rows {
        for c in 0..cols {
            data.push(f(r, c));
        }
    }
    Matrix2 {
        rows,
        cols,
        data,
        csr: None,
    }
}

/// 2 sensory -> 4 hidden (recurrent, cell 3 inhibitory) -> 1 output.
fn small_snapshot() -> Snapshot {
    let mut s = Snapshot::default();
    s.net.num_sensory_neurons = 2;
    s.net.num_hidden_layers = 1;
    s.net.num_output_neurons = 1;
    s.w_in = mat(4, 2, |r, c| if r == c { 0.5 } else { 0.0 });
    s.w_hh_rec = vec![mat(4, 4, |r, c| {
        if r == c {
            0.0
        } else if c == 3 {
            -0.8
        } else if (r + c) % 2 == 1 {
            0.2
        } else {
            0.0
        }
    })];
    s.w_out = mat(1, 4, |_, c| if c < 2 { 0.3 } else { 0.0 });
    s
}

#[test]
fn node_table_and_pathways() {
    let snap = small_snapshot();
    let labels = json!({"species": "Mus musculus", "licence": "CC BY 4.0"});
    let t = node_table_from_snapshot(&snap, Some(&labels));
    assert_eq!(t.len(), 7);
    assert_eq!(t.range(Population::Hidden(0)), Some(2..6));
    assert_eq!(t.meta.licence.as_deref(), Some("CC BY 4.0"));
    // Mammal: multipolar by species default.
    assert!(
        t.nodes
            .iter()
            .all(|n| n.topology.as_deref() == Some("multipolar"))
    );
    assert_eq!(snapshot_matrices(&snap).len(), 3);
    let a = analyse_snapshot(&t, &snap, AnalyticsOptions::default());
    // input 2 + recurrent (3 inhibitory from cell 3, 6 excitatory) + output 2.
    assert_eq!(a.connections, 2 + 9 + 2);
    let names = &a.pathways.groups;
    let h = names.iter().position(|g| g == "hidden L0").unwrap();
    let s = names.iter().position(|g| g == "sensory").unwrap();
    assert_eq!(a.pathways.connections[s * names.len() + h], 2);
    // Recurrent hidden->hidden: 9 of 12 possible (no self-pairs).
    assert_eq!(a.pathways.possible[h * names.len() + h], 12);
    assert!((a.pathways.probability(h, h) - 9.0 / 12.0).abs() < 1e-9);
    assert_eq!(a.ei.inhibitory_connections, 3);
    // Sign grouping finds the one inhibitory hidden cell.
    let b = analyse_snapshot(
        &t,
        &snap,
        AnalyticsOptions {
            grouping: Grouping::Sign,
            ..Default::default()
        },
    );
    let inh = b.groups.iter().find(|g| g.name == "inhibitory").unwrap();
    assert_eq!(inh.nodes, 1);
}

/// The SONATA mapping's columnar `node_attributes` and licence object.
#[test]
fn columnar_sonata_node_attributes() {
    let snap = small_snapshot();
    let labels = json!({
        "species": "Drosophila melanogaster",
        "licence": {"licence": "CC BY 4.0", "source": "MaleCNS v1.0"},
        "node_attributes": {
            "population": ["s", "s", "h", "h", "h", "h"],
            "node_id": [0, 1, 0, 1, 2, 3],
            "role": ["sensory", "sensory", "hidden", "hidden", "hidden", "hidden"],
            "dense_index": [0, 1, 0, 1, 2, 3],
            "type_name": [null, null, "KC", "KC", "MBON", "PN"],
            "mtype": [null, null, "KCab", "KCab", null, "PN"],
            "etype": [null, null, null, null, null, null],
            "region": [null, null, "MB", "MB", null, "AL"],
            "layer": [null, null, null, null, "2", null],
            "synapse_class": [null, null, "EXC", "EXC", "INH", "EXC"],
            "topology": ["unknown", "unknown", "unipolar", "unipolar", "unipolar", "unknown"],
            "topology_confidence": [null, null, 0.9, 0.9, 0.75, null],
        }
    });
    let t = node_table_from_snapshot(&snap, Some(&labels));
    assert_eq!(t.meta.licence.as_deref(), Some("CC BY 4.0"));
    assert_eq!(t.meta.attribution.as_deref(), Some("MaleCNS v1.0"));
    let h = t.range(Population::Hidden(0)).unwrap();
    let kc = &t.nodes[h.start];
    assert_eq!(kc.mtype.as_deref(), Some("KCab"));
    assert_eq!(kc.region.as_deref(), Some("MB"));
    assert_eq!(kc.topology_confidence, Some(0.9));
    let mbon = &t.nodes[h.start + 2];
    assert_eq!(
        mbon.mtype.as_deref(),
        Some("MBON"),
        "type_name when no mtype"
    );
    assert_eq!(mbon.region.as_deref(), Some("layer 2"));
    // "unknown" is not a measurement: the species default (unipolar) fills it.
    let pn = &t.nodes[h.start + 3];
    assert_eq!(pn.topology.as_deref(), Some("unipolar"));
    assert_eq!(pn.topology_basis.as_deref(), Some("species default"));
}

#[test]
fn drill_down_lists_strongest_first() {
    let snap = small_snapshot();
    let t = node_table_from_snapshot(&snap, None);
    let a = analyse_snapshot(&t, &snap, AnalyticsOptions::default());
    let mats = snapshot_matrices(&snap);
    let kinds: Vec<_> = mats
        .iter()
        .map(|(k, v)| (*k, v.nrows(), v.ncols()))
        .collect();
    let cancel = AtomicBool::new(false);
    let d = drill_down_chunked(
        &t,
        &kinds,
        &AnalyticsOptions::default(),
        &a.pathways.groups,
        "hidden L0",
        "hidden L0",
        2,
        &cancel,
        |k, f| {
            if let Some((_, v)) = mats.iter().find(|m| m.0 == k) {
                f(v.view());
            }
        },
    )
    .unwrap();
    assert_eq!(d.total, 9);
    assert_eq!(d.rows.len(), 2);
    assert!((d.rows[0].weight + 0.8).abs() < 1e-9);
    assert_eq!(d.rows[0].matrix, MatrixKind::Recurrent(0).label());
}

#[test]
fn canonical_topologies_and_morphometrics() {
    let hints = TopologyHints::default();
    let uni = analyse(
        "u",
        "canonical",
        "canonical",
        &canonical(NeuronTopology::Unipolar),
        &hints,
        10_000,
    );
    let multi = analyse(
        "m",
        "canonical",
        "canonical",
        &canonical(NeuronTopology::Multipolar),
        &hints,
        10_000,
    );
    assert_eq!(uni.inference.class, NeuronTopology::Unipolar);
    assert_eq!(uni.inference.soma_on_path, Some(false));
    assert_eq!(multi.inference.class, NeuronTopology::Multipolar);
    assert_eq!(multi.inference.soma_on_path, Some(true));
    assert_eq!(uni.metrics.stems, 1);
    assert!(multi.metrics.stems >= 3);
    assert!(uni.metrics.soma_relation.junction_path_um.unwrap_or(0.0) > 10.0);
    assert!(uni.render.siz.is_some());
    assert!(multi.metrics.total_area_um2 > 0.0);
    assert!(!multi.metrics.sholl_crossings.is_empty());
    let rows = compare(&uni, &multi);
    assert!(rows.iter().any(|r| r.metric == "stems"));
}

#[test]
fn swc_metrics_from_file() {
    let swc = "# test\n1 1 0 0 0 5 -1\n2 3 0 10 0 1 1\n3 3 0 20 0 1 2\n4 3 5 30 0 0.5 3\n5 3 -5 30 0 0.5 3\n6 2 0 -10 0 0.6 1\n";
    let lines = aarnn_sonata::morph::parse_swc(swc).unwrap();
    let m = aarnn_sonata::morph::swc_morphology(&lines);
    let met = morphometrics(&m, None, 5.0);
    // Root sections start at their first sample (MorphIO): 10 + 2 x 11.18.
    assert!((met.total_length_um - (10.0 + 2.0 * 125f64.sqrt())).abs() < 1e-6);
    assert_eq!(met.bifurcations, 1);
    assert!(met.max_branch_order >= 2);
    assert!(met.soma.present);
}

fn step(amp: f64) -> Protocol {
    Protocol::Step {
        amp_na: amp,
        delay_ms: 20.0,
        duration_ms: 200.0,
        total_ms: 250.0,
    }
}

#[test]
fn tier0_point_neuron_fires_with_current() {
    let cell = CellSpec::from_morphology(
        "m",
        canonical(NeuronTopology::Multipolar),
        "canonical",
        &TopologyHints::default(),
        "aarnn",
        "RS",
    );
    let cancel = AtomicBool::new(false);
    let quiet = simulate(
        &cell,
        &SimRequest {
            protocol: step(0.0),
            inject_at: Site::Soma,
            record: vec![],
            tier: TierRequest::Fixed(0),
            budget: None,
            ..Default::default()
        },
        &cancel,
    )
    .unwrap();
    assert_eq!(quiet.sweeps[0].features.spike_count, 0);
    let driven = simulate(
        &cell,
        &SimRequest {
            protocol: step(2.0),
            inject_at: Site::Soma,
            record: vec![],
            tier: TierRequest::Fixed(0),
            budget: None,
            ..Default::default()
        },
        &cancel,
    )
    .unwrap();
    assert!(driven.sweeps[0].features.spike_count > 0);
    assert_eq!(driven.cell.tier, 0);
}

/// The biology the owner asked for: in a unipolar (insect) cell the soma is
/// off the signal path and passive, so the spike seen at the soma is smaller
/// than at the SIZ; in a multipolar (vertebrate) cell the SIZ sits next to
/// the soma and the excitable soma fires a full somatic spike.
#[test]
fn unipolar_soma_sees_attenuated_spikes() {
    let cancel = AtomicBool::new(false);
    let run = |class: NeuronTopology, species: &str| {
        let hints = TopologyHints {
            species: Some(species.into()),
            ..Default::default()
        };
        let cell =
            CellSpec::from_morphology("c", canonical(class), "canonical", &hints, "aarnn", "RS");
        let r = simulate(
            &cell,
            &SimRequest {
                protocol: Protocol::Family {
                    family: Family::ApWaveform,
                    rheobase_na: None,
                    amps_na: vec![],
                },
                inject_at: Site::Siz,
                record: vec![],
                tier: TierRequest::Fixed(1),
                budget: None,
                ..Default::default()
            },
            &cancel,
        )
        .unwrap();
        assert_eq!(r.cell.tier, 1);
        assert!(r.cell.compartments > 5);
        let s = r
            .sweeps
            .iter()
            .find(|s| s.features.spike_count > 0)
            .expect("some sweep spikes");
        (
            r.cell.soma_on_path,
            s.features.soma_siz_amplitude_ratio.unwrap(),
        )
    };
    let (u_path, u_ratio) = run(NeuronTopology::Unipolar, "Drosophila melanogaster");
    let (m_path, m_ratio) = run(NeuronTopology::Multipolar, "Mus musculus");
    assert_eq!(u_path, Some(false));
    assert_eq!(m_path, Some(true));
    assert!(
        u_ratio < m_ratio,
        "unipolar soma/SIZ amplitude {u_ratio:.3} should be below multipolar {m_ratio:.3}"
    );
}

#[test]
fn auto_tier_follows_depth_and_budget() {
    let mut cell = CellSpec::from_morphology(
        "m",
        canonical(NeuronTopology::Multipolar),
        "canonical",
        &TopologyHints::default(),
        "aarnn",
        "RS",
    );
    cell.network_depth = 1;
    let cancel = AtomicBool::new(false);
    let r = simulate(
        &cell,
        &SimRequest {
            protocol: step(0.5),
            inject_at: Site::Soma,
            record: vec![],
            tier: TierRequest::Auto,
            budget: None,
            ..Default::default()
        },
        &cancel,
    )
    .unwrap();
    assert_eq!(r.cell.tier, 1);
    // A tiny budget forces the tier down, and the reason says so.
    cell.network_depth = 2;
    let r = simulate(
        &cell,
        &SimRequest {
            protocol: step(0.5),
            inject_at: Site::Soma,
            record: vec![],
            tier: TierRequest::Auto,
            budget: Some(1.0e4),
            ..Default::default()
        },
        &cancel,
    )
    .unwrap();
    assert_eq!(r.cell.tier, 0);
    assert!(r.cell.tier_reason.contains("lowered"));
}

#[test]
fn library_scan_filter_facets() {
    let dir = std::env::temp_dir().join(format!("aarnn-neuro-lib-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.as_path();
    std::fs::create_dir_all(root.join("fly")).unwrap();
    std::fs::write(
        root.join("fly/pn.swc"),
        "1 1 0 0 0 8 -1\n2 3 0 4 0 1 1\n3 3 0 60 0 1 2\n4 3 50 90 0 0.5 3\n5 2 -50 80 0 0.5 3\n",
    )
    .unwrap();
    std::fs::write(
        root.join("fly/pn.swc.provenance.json"),
        r#"{"species": "Drosophila melanogaster", "licence": "CC BY 4.0", "attribution": "Example lab"}"#,
    )
    .unwrap();
    std::fs::write(
        root.join("kv.mod"),
        "NEURON {\n SUFFIX Kv3\n USEION k READ ek WRITE ik\n RANGE gbar, g\n}\nPARAMETER {\n gbar = 0.1 (S/cm2)\n}\n",
    )
    .unwrap();
    let snap = small_snapshot();
    let mut v = serde_json::to_value(&snap).unwrap();
    v["connectome_labels"] = json!({"species": "Mus musculus"});
    std::fs::write(root.join("net.json"), v.to_string()).unwrap();
    let entries = scan_dir(root, &Default::default());
    assert_eq!(entries.len(), 3, "{entries:#?}");
    let morph = entries
        .iter()
        .find(|e| e.kind == Some(EntryKind::Morphology))
        .unwrap();
    assert_eq!(morph.licence.as_deref(), Some("CC BY 4.0"));
    assert_eq!(morph.species.as_deref(), Some("Drosophila melanogaster"));
    let net = entries
        .iter()
        .find(|e| e.kind == Some(EntryKind::Network))
        .unwrap();
    assert_eq!(net.neurons, Some(7));
    assert_eq!(net.connections, Some(13));
    let f = facets(&entries);
    assert_eq!(f.species.len(), 2);
    let only_fly = filter(
        &entries,
        &LibraryFilter {
            species: Some("drosophila".into()),
            ..Default::default()
        },
    );
    assert_eq!(only_fly.len(), 1);
    let nm = entries
        .iter()
        .find(|e| e.kind == Some(EntryKind::IonChannelModel))
        .unwrap();
    assert_eq!(nm.detail["suffix"], "Kv3");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn nmodl_header_units() {
    let v = parse_nmodl_header(
        "COMMENT\nx\nENDCOMMENT\nNEURON { SUFFIX NaT\n USEION na READ ena WRITE ina\n RANGE gNaTbar }\nPARAMETER {\n gNaTbar = 0.00001 (S/cm2) : max\n celsius (degC)\n}\n",
    );
    assert_eq!(v["suffix"], "NaT");
    assert_eq!(v["parameters"][0]["unit"], "S/cm2");
    assert_eq!(v["parameters"][1]["name"], "celsius");
}

/// The e-code families reproduce the reference single-cell waveforms
/// (current-clamp plots of IDRest, APWaveform, IV and FirePattern: off
/// until 249 ms, on from 250 ms, off again at the step end, trace end).
#[test]
fn family_waveforms_match_reference_ecodes() {
    use crate::neuro_explorer::single_neuron::stimulus_preview;
    for (family, prefix, on_until, total) in [
        (Family::IdRest, "IDREST", 1599.0, 1850.0),
        (Family::ApWaveform, "AP_WAVEFORM", 299.0, 550.0),
        (Family::Iv, "IV", 3249.0, 3500.0),
        (Family::FirePattern, "FIRE_PATTERN", 3849.0, 4100.0),
    ] {
        let p = Protocol::Family {
            family,
            rheobase_na: None,
            amps_na: vec![0.25, 0.5, 0.75],
        };
        assert_eq!(p.shape(), (3, total));
        let preview = stimulus_preview(&p, 0.0);
        assert_eq!(preview.len(), 3);
        for ((label, pts), amp) in preview.iter().zip([0.25, 0.5, 0.75]) {
            assert_eq!(label, &format!("{prefix}_{amp}"));
            let at = |t: f64| {
                pts.iter()
                    .min_by(|a, b| (a[0] - t).abs().total_cmp(&(b[0] - t).abs()))
                    .unwrap()[1]
            };
            assert_eq!(at(240.0), 0.0, "{label} before onset");
            assert_eq!(at(251.0), amp, "{label} at onset");
            assert_eq!(at(on_until - 1.0), amp, "{label} before offset");
            assert_eq!(at(on_until + 2.0), 0.0, "{label} after offset");
            assert!((pts.last().unwrap()[0] - total).abs() < 1e-9);
        }
    }
    assert_eq!(Family::from_name("ap_waveform"), Some(Family::ApWaveform));
    assert_eq!(Family::from_name("IDRest"), Some(Family::IdRest));
}

/// Holding current and pulses shape the stimulus; relative amplitudes
/// scale by the threshold current.
#[test]
fn holding_pulses_and_relative_scaling() {
    use crate::neuro_explorer::single_neuron::stimulus_preview;
    let p = Protocol::Pulses {
        amp_na: 1.0,
        width_ms: 5.0,
        frequency_hz: 50.0,
        delay_ms: 100.0,
        duration_ms: 100.0,
        total_ms: 300.0,
    };
    let (_, pts) = &stimulus_preview(&p, -0.1)[0];
    let at = |t: f64| {
        pts.iter()
            .min_by(|a, b| (a[0] - t).abs().total_cmp(&(b[0] - t).abs()))
            .unwrap()[1]
    };
    assert!((at(50.0) + 0.1).abs() < 1e-12, "holding before the pulses");
    assert!((at(102.0) - 0.9).abs() < 1e-12, "pulse on top of holding");
    assert!((at(110.0) + 0.1).abs() < 1e-12, "between pulses");
    assert!(
        (at(122.0) - 0.9).abs() < 1e-12,
        "second pulse at 20 ms period"
    );
    match (Protocol::Steps {
        amps_na: vec![100.0, 200.0],
        delay_ms: 0.0,
        duration_ms: 1.0,
        total_ms: 2.0,
    })
    .scaled(0.004)
    {
        Protocol::Steps { amps_na, .. } => assert_eq!(amps_na, vec![0.4, 0.8]),
        _ => unreachable!(),
    }
}

/// eFEL-named features of a synthetic spike train: regular 50 Hz spikes
/// during a 500 ms step from a -70 mV baseline.
#[test]
fn efeatures_of_regular_train() {
    use crate::neuro_explorer::single_neuron::efeatures;
    let dt = 0.05;
    let n = (800.0 / dt) as usize;
    let mut v = vec![-70.0f32; n];
    for (i, x) in v.iter_mut().enumerate() {
        let t = i as f64 * dt;
        if (100.0..600.0).contains(&t) {
            *x = -60.0;
            // Spike every 20 ms starting at 110 ms: 1 ms rise, 1 ms fall,
            // 3 ms AHP at -65 mV.
            let ph = (t - 110.0).rem_euclid(20.0);
            if t >= 110.0 {
                if ph < 1.0 {
                    *x = (-60.0 + 90.0 * ph) as f32;
                } else if ph < 2.0 {
                    *x = (30.0 - 95.0 * (ph - 1.0)) as f32;
                } else if ph < 5.0 {
                    *x = -65.0;
                }
            }
        }
    }
    let f = efeatures(&v, dt, 100.0, 600.0, Some(0.5));
    assert_eq!(f["spike_count"], 25.0);
    assert!((f["voltage_base"] + 70.0).abs() < 1e-6);
    assert!(
        (f["time_to_first_spike"] - 11.0).abs() < 0.2,
        "{}",
        f["time_to_first_spike"]
    );
    assert!((f["doublet_ISI"] - 20.0).abs() < 0.1);
    assert!(f["ISI_CV"] < 0.01);
    assert!((f["mean_frequency"] - 25.0 * 1000.0 / (f["time_to_last_spike"])).abs() < 1e-6);
    assert!((f["AP_height"] - 30.0).abs() < 0.5);
    assert!(
        (f["AP_amplitude"] - 90.0).abs() < 5.0,
        "{}",
        f["AP_amplitude"]
    );
    assert!((f["AHP_depth_abs"] + 65.0).abs() < 1e-6);
    assert!((f["AHP_depth"] - 5.0).abs() < 1e-6);
    assert!(f["AP_duration_half_width"] > 0.5 && f["AP_duration_half_width"] < 1.5);
    assert!((f["AP_peak_upstroke"] - 90.0).abs() < 1.0);
    assert_eq!(f["depol_block_bool"], 0.0);
}

/// Standard measurements of a hand-built Y-shaped dendrite: root 10 µm
/// along +x, two 5 µm children at ±90°, diameters 2 -> 1.
#[test]
fn neurom_measurements_of_a_y_tree() {
    use crate::neuro_explorer::measure::{measurements, summary};
    use crate::neuro_explorer::morph::{BASAL, Morphology, Section};
    let mut m = Morphology::default();
    m.soma = vec![[0.0, 0.0, 0.0, 4.0]];
    m.soma_kind = "single_point".into();
    m.sections = vec![
        Section {
            section_type: BASAL,
            parent: None,
            points: vec![[2.0, 0.0, 0.0, 2.0], [12.0, 0.0, 0.0, 2.0]],
            ..Default::default()
        },
        Section {
            section_type: BASAL,
            parent: Some(0),
            points: vec![[12.0, 0.0, 0.0, 2.0], [12.0, 5.0, 0.0, 1.0]],
            ..Default::default()
        },
        Section {
            section_type: BASAL,
            parent: Some(0),
            points: vec![[12.0, 0.0, 0.0, 2.0], [12.0, -5.0, 0.0, 1.0]],
            ..Default::default()
        },
    ];
    let ms = measurements(&m);
    let get = |domain: &str, label: &str| {
        ms.iter()
            .find(|k| k.structural_domain == domain && k.pref_label == label)
            .unwrap_or_else(|| panic!("{domain}/{label} missing"))
    };
    let raw = |d: &str, l: &str| get(d, l).item("raw").unwrap();
    assert_eq!(raw("basal_dendrite", "number_of_sections"), 3.0);
    assert_eq!(raw("basal_dendrite", "number_of_bifurcations"), 1.0);
    assert_eq!(raw("basal_dendrite", "number_of_leaves"), 2.0);
    assert!((raw("basal_dendrite", "total_length") - 20.0).abs() < 1e-9);
    let orders = get("basal_dendrite", "section_branch_orders");
    assert_eq!(orders.item("minimum"), Some(0.0));
    assert_eq!(orders.item("maximum"), Some(1.0));
    // Path distance to the end of each child: 10 + 5.
    let term = get("basal_dendrite", "terminal_path_lengths");
    assert!((term.item("mean").unwrap() - 15.0).abs() < 1e-9);
    // Children leave at +y and -y: local and remote angles are pi.
    let local = get("basal_dendrite", "local_bifurcation_angles");
    assert!((local.item("mean").unwrap() - std::f64::consts::PI).abs() < 1e-9);
    assert_eq!(
        get("basal_dendrite", "partition_asymmetry").item("mean"),
        Some(0.0)
    );
    assert_eq!(
        get("basal_dendrite", "sibling_ratios").item("mean"),
        Some(1.0)
    );
    // Strahler: leaves 1, the root 2.
    assert_eq!(
        get("basal_dendrite", "section_strahler_orders").item("maximum"),
        Some(2.0)
    );
    // Radial distance of the child ends from the soma centre: sqrt(144+25).
    let rad = get("basal_dendrite", "section_term_radial_distances");
    assert!((rad.item("mean").unwrap() - 13.0).abs() < 1e-9);
    assert_eq!(raw("neuron_morphology", "number_of_neurites"), 1.0);
    assert!((raw("neuron_morphology", "total_width") - 10.0).abs() < 1e-9);
    assert!((raw("neuron_morphology", "total_height") - 10.0).abs() < 1e-9);
    assert!((raw("soma", "soma_radius") - 2.0).abs() < 1e-9);
    let s = summary(&[1.0, 2.0, 3.0, 4.0]).unwrap();
    assert_eq!(s[2], 2.5);
    assert!((s[4] - 1.118_033_988_749_895).abs() < 1e-12);
}

/// The form adapter: defaults convert to a request; lists expand into a
/// grid of coordinates; limits are enforced.
#[test]
fn form_scan_expansion_and_validation() {
    use crate::neuro_explorer::form::{
        coordinate_count, default_values, expand_single_neuron, single_neuron_form,
    };
    let schema = single_neuron_form();
    let mut v = default_values(&schema);
    assert_eq!(v["stimulus"]["variant"], "ecode");
    let runs = expand_single_neuron(&v).unwrap();
    assert_eq!(runs.len(), 1);
    assert!(matches!(
        runs[0].1.protocol,
        Protocol::Family {
            family: Family::IdRest,
            ..
        }
    ));
    v["stimulus"]["variant"] = json!("step");
    v["stimulus"]["amp_na"] = json!([0.1, 0.2, 0.3]);
    v["initialize"]["holding_na"] = json!([0.0, -0.1]);
    assert_eq!(coordinate_count(&schema, &v), 6);
    let runs = expand_single_neuron(&v).unwrap();
    assert_eq!(runs.len(), 6);
    assert!(runs.iter().any(|(label, r)| label.contains("amp_na=0.3")
        && label.contains("holding_na=-0.1")
        && r.holding_na == -0.1
        && matches!(r.protocol, Protocol::Step { amp_na, .. } if amp_na == 0.3)));
    v["stimulus"]["amp_na"] = json!(500.0);
    assert!(expand_single_neuron(&v).is_err());
    v["stimulus"]["amp_na"] = json!(0.5);
    v["initialize"]["tier"] = json!("7");
    assert!(expand_single_neuron(&v).is_err());
}

/// The proposed-change hook: an assistant's whole-form proposal becomes
/// per-field rows; only the accepted rows are applied.
#[test]
fn form_proposal_diff_and_partial_accept() {
    use crate::neuro_explorer::form::{apply_changes, default_values, diff, single_neuron_form};
    let schema = single_neuron_form();
    let current = default_values(&schema);
    assert!(diff(&schema, &current, &current).is_empty());
    let mut proposed = current.clone();
    proposed["stimulus"]["variant"] = json!("step");
    proposed["stimulus"]["amp_na"] = json!([0.2, 0.4]);
    proposed["initialize"]["holding_na"] = json!(-0.05);
    let changes = diff(&schema, &current, &proposed);
    let keys: Vec<&str> = changes.iter().map(|c| c.key.as_str()).collect();
    assert!(keys.contains(&"variant") && keys.contains(&"amp_na") && keys.contains(&"holding_na"));
    let accepted: Vec<_> = changes
        .into_iter()
        .filter(|c| c.key != "holding_na")
        .collect();
    let next = apply_changes(&current, &accepted);
    assert_eq!(next["stimulus"]["variant"], "step");
    assert_eq!(next["stimulus"]["amp_na"], json!([0.2, 0.4]));
    assert_eq!(
        next["initialize"]["holding_na"],
        current["initialize"]["holding_na"]
    );
}

#[test]
fn find_morphology_resolves_inside_root_only() {
    use crate::neuro_explorer::library::find_morphology;
    let dir = std::env::temp_dir().join(format!("aarnn-neuro-morph-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("morphologies")).unwrap();
    std::fs::write(dir.join("morphologies/cellA.swc"), "1 1 0 0 0 1 -1\n").unwrap();
    assert_eq!(
        find_morphology(&dir, "cellA"),
        Some(dir.join("morphologies/cellA.swc"))
    );
    assert_eq!(find_morphology(&dir, "../cellA"), None);
    assert_eq!(find_morphology(&dir, "missing"), None);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn embodiment_registry_binding_check_and_provenance() {
    use crate::neuro_explorer::embody::{
        ChannelMatch, ChannelSource, Engine, NetworkIo, binding_check, embodiments, io_fit,
    };
    let dir = std::env::temp_dir().join(format!("aarnn-neuro-embody-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let emb = dir.join("sim/content/embodiments");
    std::fs::create_dir_all(emb.join("generated")).unwrap();
    std::fs::create_dir_all(emb.join("webots")).unwrap();
    std::fs::create_dir_all(dir.join("qa/fixtures/lec-crow")).unwrap();
    std::fs::write(
        dir.join("qa/fixtures/lec-crow/CURRENT.md"),
        "# x\n\n| Profile | webots | mujoco |\n| --- | --- | --- |\n| ugot_spider | not_run | fail |\n",
    )
    .unwrap();
    std::fs::write(
        emb.join("generated/registry.generated.json"),
        json!({"schema_version": 1, "profiles": [
            {"id": "hexapod", "aliases": ["freenove"], "sensory": 34, "output": 18,
             "model": "hexapod.xml", "record": "hexapod.json", "config": "hexapod.config.json"},
            {"id": "ugot_spider", "aliases": [], "sensory": 20, "output": 12,
             "model": "ugot_spider.xml", "record": "ugot_spider.json", "config": "x"},
            {"id": "../evil", "sensory": 1, "output": 1}
        ]})
        .to_string(),
    )
    .unwrap();
    // A small hexapod record: 2 joint angles, 1 foot contact, 1 gyro, 2 motors.
    std::fs::write(
        emb.join("generated/hexapod.json"),
        json!({"digest": "m1", "controller_transfer": "legacy; calibration unvalidated",
               "io": {"digest": "io1", "dt_us": 2000,
                      "sensors": [
                          {"name": "s_coxa", "kind": "legacy-angle"},
                          {"name": "s_femur", "kind": "legacy-angle"},
                          {"name": "s_foot", "kind": "legacy-contact"},
                          {"name": "s_gyro.x", "kind": "legacy-gyro"}],
                      "output_names": ["o_coxa", "o_femur"]}})
        .to_string(),
    )
    .unwrap();
    for f in [
        "generated/hexapod.xml",
        "generated/hexapod.usda",
        "webots/hexapod.wbt",
    ] {
        std::fs::write(emb.join(f), "x").unwrap();
    }
    let bodies = embodiments(&emb);
    assert_eq!(bodies.len(), 2, "path-like ids are refused");
    let hex = &bodies[0];
    assert_eq!(hex.id, "hexapod");
    assert!(hex.legacy);
    let opt = |e: Engine| hex.engines.iter().find(|o| o.engine == e).unwrap();
    assert!(
        opt(Engine::Webots).available
            && opt(Engine::Mujoco).available
            && opt(Engine::Isaac).available
    );
    assert!(!opt(Engine::FreenoveHexapod).available);
    assert!(hex.engines.iter().all(|o| o.portability == "untested"));
    let spider = &bodies[1];
    assert!(
        spider
            .engines
            .iter()
            .all(|o| o.engine != Engine::FreenoveHexapod)
    );
    assert_eq!(
        spider
            .engines
            .iter()
            .find(|o| o.engine == Engine::Mujoco)
            .unwrap()
            .acceptance
            .as_deref(),
        Some("fail")
    );
    assert!(io_fit(34, 18, hex).direct);
    assert!(!io_fit(30, 20, hex).direct);

    // Labelled network: three sensors match, one network cell matches nothing.
    let net = NetworkIo {
        name: "n".into(),
        sensory: vec![
            Some("s_coxa".into()),
            Some("s_femur".into()),
            Some("s_gyro.x".into()),
            Some("eye".into()),
        ],
        outputs: vec![Some("o_coxa".into()), Some("o_femur".into())],
        dt_ms: Some(1.0),
        pinned_io_digest: Some("io1".into()),
    };
    let sim = binding_check(&emb, hex, Engine::Mujoco, &net).unwrap();
    assert_eq!(sim.sensor_coverage.matched, 3);
    assert_eq!(sim.sensor_coverage.unmatched_body, 1, "the foot");
    assert_eq!(sim.sensor_coverage.unmatched_network, 1, "the eye");
    assert_eq!(sim.sensor_coverage.real, 3);
    assert_eq!(sim.motor_coverage.matched, 2);
    assert!(sim.clock_ok && sim.digest_ok == Some(true));
    assert!(!sim.bindable, "an unmatched network cell is a problem");
    assert!(sim.portability.starts_with("untested"));
    // The real robot: joint angles are efference-copy estimates, the gyro is real.
    let real = binding_check(&emb, hex, Engine::FreenoveHexapod, &net).unwrap();
    assert_eq!(real.sensor_coverage.estimated, 2);
    assert_eq!(real.sensor_coverage.real, 1);
    let foot = real
        .sensors
        .iter()
        .find(|c| c.body.as_deref() == Some("s_foot"))
        .unwrap();
    assert_eq!(foot.source, ChannelSource::Unavailable);
    assert_eq!(foot.matched, ChannelMatch::UnmatchedBody);
    // Clock and digest mismatches are reported.
    let bad = NetworkIo {
        dt_ms: Some(0.3),
        pinned_io_digest: Some("other".into()),
        ..net.clone()
    };
    let b = binding_check(&emb, hex, Engine::Webots, &bad).unwrap();
    assert!(!b.clock_ok && b.digest_ok == Some(false));
    // Unlabelled network with equal counts binds by position, unverified.
    let anon = NetworkIo {
        sensory: vec![None; 4],
        outputs: vec![None; 2],
        ..net.clone()
    };
    let p = binding_check(&emb, hex, Engine::Webots, &anon).unwrap();
    assert_eq!(p.sensor_coverage.positional, 4);
    assert!(!p.bindable);
    let _ = std::fs::remove_dir_all(&dir);
}
