// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Runner import snapshot from a fragment: one hidden layer, dense
//! matrices, no morphology. Same format and network defaults as
//! `Circuit.write` in `scripts/aarnn_circuit.py`; written as a stream because
//! a pathway of a few thousand cells is a large dense matrix.

use std::collections::HashMap;
use std::io::{BufWriter, Write};
use std::path::Path;

use serde_json::{Map, Value, json};

use crate::fragment::Fragment;

pub const NEWBORN_TYPE: &str = "Growth:newborn";
pub const SENSORY_TYPE: &str = "Sensory:tonic";

#[derive(Debug, Clone)]
pub struct OutputSpec {
    pub label: String,
    /// A type declared in the fragment.
    pub ty: String,
}

#[derive(Debug, Clone)]
pub struct SnapshotSpec {
    /// Embodiment profile (nao, hexapod, ...).
    pub profile: String,
    /// `network.json` (the template every designed circuit starts from).
    pub template: Value,
    pub outputs: Vec<OutputSpec>,
    pub synaptic_gain: f64,
    /// Runtime `aarnn_layer_depth` (see [`crate::framework::runtime_depth`]
    /// for the depth each biomimicry is calibrated at).
    pub depth: u8,
    /// `None`: growth on unless C. elegans (owner rule: growth on everywhere).
    pub growth: Option<bool>,
    /// Strip active dendrites / adaptive thresholds / STP from the base.
    pub exact_cells: bool,
    pub extra_net: Map<String, Value>,
    pub labels: Map<String, Value>,
}

/// Reversal potential of designed inhibitory synapses (mV; GABA-A/glycine).
pub const INHIBITORY_REVERSAL_MV: f64 = -75.0;

impl SnapshotSpec {
    pub fn new(profile: &str, template: Value, outputs: Vec<OutputSpec>) -> Self {
        Self {
            profile: profile.into(),
            template,
            outputs,
            synaptic_gain: 1.0,
            depth: 0,
            growth: None,
            exact_cells: false,
            extra_net: Map::new(),
            labels: Map::new(),
        }
    }
}

fn graded_off() -> Map<String, Value> {
    let v = json!({
        "graded_enabled": false, "graded_tau_ms": 30.0, "graded_v_rest_mv": -70.0,
        "graded_input_resistance": 5.0, "graded_release_v_half_mv": -50.0,
        "graded_release_slope_mv": 5.0, "graded_release_max_hz": 50.0,
        "graded_plateau_mv": 0.0, "graded_plateau_v_half_mv": -55.0,
        "graded_plateau_slope_mv": 3.0, "graded_e_exc_mv": 0.0, "graded_e_inh_mv": -80.0,
        "tonic_current": 0.0
    });
    v.as_object().cloned().unwrap()
}

/// Neuromodulator-drive tag of a sensor (see `sensory_modality` in
/// `scripts/aarnn_circuit.py`): `spec.neuromod` if given; light for
/// receptors whose value rises with light; other otherwise (a cone reports
/// glutamate, high in the dark).
pub fn neuromod_tag(s: &crate::fragment::Sensor) -> String {
    if let Some(t) = s.spec.get("neuromod").and_then(Value::as_str) {
        return t.into();
    }
    if s.modality == "vision" && s.spec.get("polarity").and_then(Value::as_str) != Some("dark_high")
    {
        return "light".into();
    }
    "other".into()
}

/// The `net` block: template plus the designed-circuit settings.
pub fn net_block(frag: &Fragment, spec: &SnapshotSpec) -> Map<String, Value> {
    let mut net: Map<String, Value> = spec
        .template
        .get("net")
        .unwrap_or(&spec.template)
        .as_object()
        .cloned()
        .unwrap_or_default();
    let n = frag.cells.len();
    let growth = spec
        .growth
        .unwrap_or(!matches!(spec.profile.as_str(), "celegans" | "c_elegans"));
    let edge_p = if growth {
        net.get("new_edge_prob")
            .and_then(Value::as_f64)
            .filter(|x| *x > 0.0)
            .unwrap_or(0.05)
    } else {
        0.0
    };
    let max_total = (n + spec.outputs.len()).max(
        net.get("max_total_neurons")
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize,
    );
    let set = json!({
        "num_sensory_neurons": frag.sensors.len(), "num_hidden_layers": 1,
        "num_hidden_per_layer_initial": n, "num_output_neurons": spec.outputs.len(),
        "io_channels_are_biological": false, "sensory_target_layer": 0, "output_source_layer": 0,
        "max_total_neurons": max_total,
        "growth_enabled": growth, "morpho_growth_enabled": false, "use_morphology": false,
        "use_aarnn_delays": false, "aarnn_layer_depth": spec.depth, "max_layers": 1,
        "new_edge_prob": edge_p, "development_stage_mode": "manual",
        "development_pruning_interval_ms": 1.0e12, "sleep_enabled": false,
        "world_model_enabled": false, "theta_rhythm_enabled": false,
        "thalamic_gating_enabled": false, "aarnn_dale_strictness": 0.0,
        "aarnn_gap_junction_strength": 0.0, "volume_transmission_enabled": false,
        "aarnn_synaptic_scaling_strength": 0.0, "aarnn_myelination_enabled": false,
        "aarnn_import_topology_rewire_enabled": false,
        "aarnn_import_topology_rewire_keep_fraction": 1.0, "aarnn_plasticity_enabled": false,
        "aarnn_output_gain_floor_enabled": false, "aarnn_synaptic_energy_randomness": 0.0,
        "perceptual_loop_enabled": false, "aarnn_resonance_gain": 0.0,
        "aarnn_ambient_energy_level": 0.0, "clumping_design": "None", "brain_regions": []
    });
    net.extend(set.as_object().cloned().unwrap());
    if growth {
        // Newborns join nearly silent and keep designed wiring intact
        // (scripts/aarnn_circuit.py, measured on the hexapod, 24 Nov).
        let scale = 0.0025;
        let nb = json!({
            "growth_new_synapse_scale": scale, "migrate_in_prob": 0.0, "migrate_out_prob": 0.0,
            "p_in": 0.25, "p_out": 0.25, "growth_placement_mode": "high",
            "growth_io_floor_enabled": false, "growth_newborn_type": NEWBORN_TYPE,
            "initial_synaptic_weight": 0.15 * scale, "morpho_synapse_migration_enabled": false
        });
        net.extend(nb.as_object().cloned().unwrap());
    }
    let mut spike_io = net
        .get("spike_io")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let known = [
        "celegans",
        "c_elegans",
        "drosophila",
        "hexapod",
        "nao",
        "zebrafish",
    ];
    let profile = if known.contains(&spec.profile.as_str()) {
        spec.profile.clone()
    } else {
        "generic".into()
    };
    spike_io.insert("profile".into(), json!(profile));
    spike_io.insert("input_strategy".into(), json!("threshold"));
    spike_io.insert("threshold".into(), json!(0.5));
    net.insert("spike_io".into(), Value::Object(spike_io));
    let mut base = net
        .get("aarnn_bio")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    base.extend(graded_off());
    base.insert("synaptic_gain".into(), json!(spec.synaptic_gain));
    if spec.exact_cells {
        base.insert("dendritic_active_enabled".into(), json!(false));
        base.insert("adaptive_threshold_enabled".into(), json!(false));
        base.insert("stp_enabled".into(), json!(false));
    }
    net.insert("aarnn_bio".into(), Value::Object(base.clone()));
    let mut types: Vec<Value> = Vec::new();
    let mut all = frag.types.clone();
    // Sensory transmission is tonic (no depression at receptor rates).
    all.entry(SENSORY_TYPE.into()).or_insert_with(|| {
        json!({"stp_enabled": false, "stp_u": 1.0, "stp_tau_rec_ms": 0.001, "stp_tau_facil_ms": 0.001})
            .as_object()
            .cloned()
            .unwrap()
    });
    for (name, bio) in &all {
        let mut b = base.clone();
        b.extend(bio.clone());
        // Linear excitation/inhibition summation (see DESIGN_GABA_TAU_MS).
        if !bio.contains_key("gaba_tau_ms") {
            b.insert("ampa_tau_ms".into(), json!(5.0));
            b.insert(
                "gaba_tau_ms".into(),
                json!(crate::fragment::DESIGN_GABA_TAU_MS),
            );
        }
        // GABA-A/glycine reversal floor: net inhibition acts as a
        // conductance towards -75 mV (runtime `inhibitory_reversal_mv`,
        // integrated semi-implicitly), so an inhibitory transient cannot
        // overshoot an Izhikevich cell into rebound spikes. Runtimes without
        // the field ignore it.
        if !bio.contains_key("inhibitory_reversal_mv") {
            b.insert(
                "inhibitory_reversal_mv".into(),
                json!(INHIBITORY_REVERSAL_MV),
            );
        }
        types.push(json!({"name": name, "bio_params": b}));
    }
    if growth && !all.contains_key(NEWBORN_TYPE) {
        let mut b = base.clone();
        b.extend(crate::fragment::graded(30.0, 20.0, 0.0));
        b.insert("graded_release_v_half_mv".into(), json!(-50.0));
        b.insert("graded_release_slope_mv".into(), json!(5.0));
        types.push(json!({"name": NEWBORN_TYPE, "bio_params": b}));
    }
    net.insert("neuron_types".into(), Value::Array(types));
    net.insert(
        "aarnn_sensory_modalities".into(),
        Value::Array(
            frag.sensors
                .iter()
                .map(|s| Value::String(neuromod_tag(s)))
                .collect(),
        ),
    );
    net.extend(spec.extra_net.clone());
    net
}

fn write_dense<W: Write>(
    w: &mut W,
    rows: usize,
    cols: usize,
    cells: &HashMap<(usize, usize), f64>,
    presence: bool,
) -> std::io::Result<()> {
    write!(w, "{{\"rows\":{rows},\"cols\":{cols},\"data\":[")?;
    let mut first = true;
    for r in 0..rows {
        for c in 0..cols {
            if !first {
                w.write_all(b",")?;
            }
            first = false;
            match cells.get(&(r, c)) {
                Some(x) if *x != 0.0 => {
                    if presence {
                        w.write_all(b"1")?;
                    } else {
                        write!(
                            w,
                            "{}",
                            serde_json::Number::from_f64(*x)
                                .map(|n| n.to_string())
                                .unwrap_or("0".into())
                        )?;
                    }
                }
                _ => w.write_all(b"0")?,
            }
        }
    }
    w.write_all(b"]}")
}

/// Writes the snapshot; returns (hidden, sensory, outputs, synapses).
pub fn write_snapshot(
    frag: &Fragment,
    spec: &SnapshotSpec,
    path: &Path,
) -> Result<(usize, usize, usize, usize), String> {
    frag.validate()?;
    for o in &spec.outputs {
        if !frag.types.contains_key(&o.ty) {
            return Err(format!("output {} has unknown type {}", o.label, o.ty));
        }
    }
    let n = frag.cells.len();
    let s = frag.sensors.len();
    let o = spec.outputs.len();
    let cidx: HashMap<&str, usize> = frag
        .cells
        .iter()
        .enumerate()
        .map(|(i, c)| (c.name.as_str(), i))
        .collect();
    let sidx: HashMap<&str, usize> = frag
        .sensors
        .iter()
        .enumerate()
        .map(|(i, c)| (c.label.as_str(), i))
        .collect();
    let oidx: HashMap<&str, usize> = spec
        .outputs
        .iter()
        .enumerate()
        .map(|(i, c)| (c.label.as_str(), i))
        .collect();
    let mut w_in = HashMap::new();
    let mut w_rec = HashMap::new();
    let mut w_out = HashMap::new();
    let mut w_gap = HashMap::new();
    for (sensor, post, w) in frag.sense_edges() {
        w_in.insert((cidx[post], sidx[sensor]), w);
    }
    for (pre, post, w) in frag.syn_edges() {
        w_rec.insert((cidx[post], cidx[pre]), w);
    }
    let mut unbound = Vec::new();
    for (pre, out, w) in frag.motor_edges() {
        match oidx.get(out) {
            Some(&k) => {
                w_out.insert((k, cidx[pre]), w);
            }
            None => unbound.push(out.to_string()),
        }
    }
    unbound.sort();
    unbound.dedup();
    if !unbound.is_empty() {
        return Err(format!(
            "motor edges to outputs the snapshot lacks: {unbound:?}"
        ));
    }
    for (a, b, g) in frag.gap_edges() {
        w_gap.insert((cidx[a], cidx[b]), g);
        w_gap.insert((cidx[b], cidx[a]), g);
    }
    let net = net_block(frag, spec);
    let layer: Vec<Value> = frag
        .cells
        .iter()
        .map(|c| json!({"x": c.pos[0], "y": c.pos[1], "z": c.pos[2], "layer": 0, "region_name": c.region, "type_name": c.ty}))
        .collect();
    let sens_nodes: Vec<Value> = (0..s)
        .map(|_| json!({"x": 0.0, "y": 0.0, "z": 0.0, "layer": 0, "region_name": "sensory", "type_name": SENSORY_TYPE}))
        .collect();
    let out_nodes: Vec<Value> = spec
        .outputs
        .iter()
        .map(|x| json!({"x": 0.0, "y": 0.0, "z": 0.0, "layer": 0, "region_name": "motor", "type_name": x.ty}))
        .collect();
    let mut labels = json!({
        "schema": "aarnn-designed-circuit-v1", "profile": spec.profile,
        "sensory_nodes": frag.sensors.iter().map(|x| x.label.clone()).collect::<Vec<_>>(),
        "hidden_nodes": frag.cells.iter().map(|x| x.name.clone()).collect::<Vec<_>>(),
        "output_nodes": spec.outputs.iter().map(|x| x.label.clone()).collect::<Vec<_>>(),
        "physical_sensory_nodes": frag.sensors.iter().map(|x| x.label.clone()).collect::<Vec<_>>(),
        "physical_output_nodes": spec.outputs.iter().map(|x| x.label.clone()).collect::<Vec<_>>(),
        "pathways": frag.meta,
    });
    labels.as_object_mut().unwrap().extend(spec.labels.clone());
    let file = std::fs::File::create(path).map_err(|e| e.to_string())?;
    let mut w = BufWriter::with_capacity(1 << 20, file);
    let io = |e: std::io::Error| e.to_string();
    w.write_all(b"{\"net\":").map_err(io)?;
    serde_json::to_writer(&mut w, &Value::Object(net)).map_err(|e| e.to_string())?;
    w.write_all(b",\"topo\":").map_err(io)?;
    serde_json::to_writer(
        &mut w,
        &json!({"layers": [layer], "sensory_nodes": sens_nodes, "output_nodes": out_nodes}),
    )
    .map_err(|e| e.to_string())?;
    w.write_all(b",\"w_in\":").map_err(io)?;
    write_dense(&mut w, n, s, &w_in, false).map_err(io)?;
    w.write_all(b",\"w_hh_fwd\":[],\"w_hh_bwd\":[],\"w_hh_rec\":[")
        .map_err(io)?;
    write_dense(&mut w, n, n, &w_rec, false).map_err(io)?;
    w.write_all(b"],\"w_out\":").map_err(io)?;
    write_dense(&mut w, o, n, &w_out, false).map_err(io)?;
    w.write_all(b",\"w_gap\":[").map_err(io)?;
    if !w_gap.is_empty() {
        write_dense(&mut w, n, n, &w_gap, false).map_err(io)?;
    }
    w.write_all(b"],\"p_in\":").map_err(io)?;
    write_dense(&mut w, n, s, &w_in, true).map_err(io)?;
    w.write_all(b",\"p_fwd\":[],\"p_bwd\":[],\"p_rec\":[")
        .map_err(io)?;
    write_dense(&mut w, n, n, &w_rec, true).map_err(io)?;
    w.write_all(b"],\"p_out\":").map_err(io)?;
    write_dense(&mut w, o, n, &w_out, true).map_err(io)?;
    w.write_all(b",\"layer_range\":null,\"rng_seed\":7,\"connectome_labels\":")
        .map_err(io)?;
    serde_json::to_writer(&mut w, &labels).map_err(|e| e.to_string())?;
    w.write_all(b"}").map_err(io)?;
    w.flush().map_err(io)?;
    Ok((n, s, o, w_in.len() + w_rec.len() + w_out.len()))
}

/// Joint range (deg) of a NAO V6 head joint (Aldebaran documentation).
pub fn joint_range_deg(joint: &str) -> [f64; 2] {
    match joint {
        "HeadYaw" => [-119.5, 119.5],
        "HeadPitch" => [-38.5, 29.5],
        _ => [-90.0, 90.0],
    }
}

/// Declares the motor outputs a pathway fragment drives and returns them in
/// snapshot order.
/// * Gaze joints (primate): graded position-code cells (500 Hz pulse
///   density) holding the joint's rest (0 deg) by tonic release, as the NAO
///   designed circuits do; the gaze integrators move them.
/// * Insect: the descending commands as pulse-density outputs for the leg
///   network: `steer.left` / `steer.right` (DNa02), `escape` (DNp01),
///   `backup` (MDN), `approach` (DNp09); 60 Hz of the DN = half density.
pub fn body_outputs(body: &crate::framework::BodySpec, frag: &mut Fragment) -> Vec<OutputSpec> {
    use crate::fragment::{exact, graded, release_tonic, w_drive_hz};
    let mut out = Vec::new();
    for joint in &body.gaze_outputs {
        let [lo, hi] = joint_range_deg(joint);
        let rest = (0.0 - lo) / (hi - lo);
        let ty = format!("Motor:{joint}");
        frag.ty(&ty, exact(graded(20.0, 500.0, release_tonic(rest))));
        out.push(OutputSpec {
            label: joint.clone(),
            ty,
        });
    }
    if frag.has_cell("loco.dn.DNa02.l") {
        frag.ty("Motor:descending", exact(graded(20.0, 500.0, 0.0)));
        let half = release_tonic(0.5);
        let w = |n: f64| w_drive_hz(half / n, 1.0, 60.0);
        let pairs: [(&str, &[&str]); 5] = [
            ("steer.left", &["loco.dn.DNa02.l"]),
            ("steer.right", &["loco.dn.DNa02.r"]),
            ("escape", &["loco.dn.DNp01.l", "loco.dn.DNp01.r"]),
            ("backup", &["loco.dn.MDN.l", "loco.dn.MDN.r"]),
            ("approach", &["loco.dn.DNp09.l", "loco.dn.DNp09.r"]),
        ];
        for (label, cells) in pairs {
            for c in cells {
                frag.motor(c, label, w(cells.len() as f64));
            }
            out.push(OutputSpec {
                label: label.into(),
                ty: "Motor:descending".into(),
            });
        }
    }
    out
}

/// Embodiment sensor records (`aarnn_embodiment::aer::Sensor` JSON) for a
/// fragment's photoreceptors, as optional sensor group `group`: kind
/// `legacy-photoreceptor`, the receptor's optical axis as a camera-frame ray
/// (MuJoCo / Webots convention: -z forward, +x right, +y up), its acceptance
/// (FWHM, rad) and transduction model (`cone` or `insect`). Bodies carry
/// them in addition to their core contract; only networks that name them
/// bind them.
pub fn embodiment_sensors(
    body: &crate::framework::BodySpec,
    frag: &Fragment,
    mount_body: &str,
    group: &str,
) -> Result<Vec<Value>, String> {
    use crate::lattice::{camera_basis, dir_from_az_el};
    let mut out = Vec::new();
    for s in frag.sensors.iter().filter(|s| s.kind == "photoreceptor") {
        let g = |k: &str| s.spec.get(k).and_then(Value::as_f64);
        let cam_name = s
            .spec
            .get("camera")
            .and_then(Value::as_str)
            .ok_or("photoreceptor without camera")?;
        let cam = body
            .cameras
            .iter()
            .find(|c| c.name == cam_name)
            .ok_or(format!("{}: camera {cam_name} not on the body", s.label))?;
        let d = dir_from_az_el(g("az_deg").ok_or("az")?, g("el_deg").ok_or("el")?);
        let [f, r, u] = camera_basis(cam);
        let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        let fwhm = g("aperture_fwhm_deg")
            .or(g("acceptance_fwhm_deg"))
            .unwrap_or(1.0);
        let model = if s.spec.get("model").and_then(Value::as_str) == Some("cone") {
            "cone"
        } else {
            "insect"
        };
        out.push(json!({
            "name": s.label, "kind": "legacy-photoreceptor", "body": mount_body, "units": "normalised",
            "range": [0, 1], "rate_hz": 500, "missing": "fault-disarm", "camera": cam_name,
            "direction": [dot(d, r), dot(d, u), -dot(d, f)], "angle_rad": fwhm.to_radians(),
            "mode": model, "group": group,
        }));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fragment::{graded, spiking, w_drive};

    #[test]
    fn writes_a_parseable_single_layer_snapshot() {
        let mut f = Fragment::new();
        f.ty("A", spiking("RS", 0.0));
        f.ty("Out", graded(20.0, 500.0, 1.0));
        f.sensor(
            "Cam.cone_L.0000",
            "vision",
            "photoreceptor",
            json!({"polarity": "dark_high"}),
        );
        f.sensor("Eye.R1-6.left.0000", "vision", "photoreceptor", json!({}));
        f.cell("vis.retina.x.0", "A", "retina", [0.0; 3], Map::new());
        f.cell("vis.retina.x.1", "A", "retina", [0.1, 0.0, 0.0], Map::new());
        f.sense("Cam.cone_L.0000", "vis.retina.x.0", 2.0);
        f.connect("vis.retina.x.0", "vis.retina.x.1", w_drive(5.0, 1.0));
        f.gap("vis.retina.x.0", "vis.retina.x.1", 0.1);
        f.motor("vis.retina.x.1", "HeadYaw", 1.5);
        let spec = SnapshotSpec::new(
            "nao",
            json!({"net": {"new_edge_prob": 0.05, "aarnn_bio": {"izh_preset": "RS"}}}),
            vec![OutputSpec {
                label: "HeadYaw".into(),
                ty: "Out".into(),
            }],
        );
        let dir = std::env::temp_dir().join(format!("aarnn-pathways-snap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("s.json");
        let (n, s, o, syn) = write_snapshot(&f, &spec, &p).unwrap();
        assert_eq!((n, s, o, syn), (2, 2, 1, 3));
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
        assert_eq!(v["w_in"]["data"].as_array().unwrap().len(), 4);
        assert_eq!(v["w_in"]["data"][0], json!(2.0));
        assert_eq!(
            v["w_hh_rec"][0]["data"][2].as_f64().unwrap(),
            w_drive(5.0, 1.0)
        );
        assert_eq!(v["w_gap"][0]["data"][1], json!(0.1));
        assert_eq!(
            v["net"]["aarnn_sensory_modalities"],
            json!(["other", "light"])
        );
        assert_eq!(v["net"]["growth_enabled"], json!(true));
        assert!(
            v["net"]["neuron_types"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["name"] == NEWBORN_TYPE)
        );
        let mut bad = spec.clone();
        bad.outputs.clear();
        assert!(
            write_snapshot(&f, &bad, &p).is_err(),
            "unbound motor edges must be refused"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn photoreceptor_records_point_through_the_camera() {
        use crate::framework::{BodySpec, PathwayDepth};
        let body = BodySpec::nao_v6();
        let f = crate::vision::primate::build(&body, PathwayDepth::Reflex).unwrap();
        let recs = embodiment_sensors(&body, &f, "HeadPitch_link", "vision_pathway").unwrap();
        assert_eq!(recs.len(), f.sensors.len());
        for (r, s) in recs.iter().zip(&f.sensors) {
            let d: Vec<f64> = r["direction"]
                .as_array()
                .unwrap()
                .iter()
                .map(|x| x.as_f64().unwrap())
                .collect();
            assert!(d[2] < 0.0, "{d:?}");
            let az = s.spec["az_deg"].as_f64().unwrap();
            // Left of the axis (az > 0) is -x in the camera frame.
            if az > 2.0 {
                assert!(d[0] < 0.0);
            }
            assert_eq!(r["mode"], "cone");
        }
    }
}
