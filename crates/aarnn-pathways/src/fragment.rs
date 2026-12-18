// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The pathway exchange format ("aarnn-pathway-fragment-v1").
//!
//! A fragment is a piece of designed circuit: per-type biology overrides,
//! named cells with anatomical positions, the sensors it needs from the body,
//! signed chemical synapses, electrical synapses, projections onto the body's
//! motor outputs and named hub ports other pathways can project to.
//! Fragments from different senses merge into one circuit; names must be
//! unique across them.
//!
//! Conventions shared by every pathway module:
//! * sensor labels `{device}.{receptor}.{index:04}` (insect eyes add the eye:
//!   `{device}.{receptor}.{eye}.{index:04}`);
//! * cell names `{modality}.{region}.{cell_type}.{index}` with biological
//!   cell-type names (fly classes for insects: L1, Mi1, T4a, LPLC2, DNa02);
//! * positions in the normalised brain box used by every AARNN network:
//!   head-centred, +x anterior, +y left, +z dorsal, the brain's largest
//!   half-extent = 1.0 (`meta.brain_half_extent_mm` gives the scale);
//! * visual and auditory space in head-centred degrees, azimuth positive to
//!   the LEFT, elevation positive UP;
//! * weights in the runtime's units, computed from the intended current with
//!   [`w_drive`] / [`w_sensor`] (ported from `scripts/aarnn_circuit.py`).

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

pub const SCHEMA: &str = "aarnn-pathway-fragment-v1";

/// Step sums of the runtime's AMPA (5 ms) / GABA (10 ms) kernels at dt 1 ms
/// with NMDA off (`scripts/aarnn_circuit.py`: KERNEL_EXC / KERNEL_INH).
pub const KERNEL_EXC: f64 = 5.52;
pub const KERNEL_INH: f64 = 10.51;
/// GABA kernel time constant of designed cell types (ms), equal to the AMPA
/// one. The runtime sums a cell's excitatory and inhibitory input before it
/// applies the kernel of the net sign, so with the template's 5 / 10 ms
/// kernels a cell whose excitation wins counts its inhibition at only
/// KERNEL_EXC / KERNEL_INH (~0.53) of nominal, and the reverse when
/// inhibition wins. That broke every push-pull design (T4's Mi1 - Mi4
/// veto, centre-surround balance). Equal kernels make excitation and
/// inhibition sum linearly at their design values; at depth 0 (the designed
/// circuits' tier) only the kernel's step sum matters, not its shape.
pub const DESIGN_GABA_TAU_MS: f64 = 5.0;
/// Full release of a graded presynaptic cell (spike-equivalents per second).
pub const RELEASE_HZ: f64 = 20.0;
/// A sensor value of 1.0 is one event per 2 ms frame.
pub const SENSOR_HZ: f64 = 500.0;

/// Weight giving `mv` mV/ms of input current when the presynaptic cell
/// releases at `release_hz` onto a type of synaptic gain `gain`.
/// Both signs use the AMPA step sum: designed types carry
/// [`DESIGN_GABA_TAU_MS`] (set by the snapshot writer).
pub fn w_drive_hz(mv: f64, gain: f64, release_hz: f64) -> f64 {
    mv / (release_hz / 1000.0 * KERNEL_EXC * gain)
}

/// [`w_drive_hz`] at a graded cell's full release (20 Hz).
pub fn w_drive(mv: f64, gain: f64) -> f64 {
    w_drive_hz(mv, gain, RELEASE_HZ)
}

/// Weight giving `mv` mV/ms at sensor value 1.0 (500 events/s).
pub fn w_sensor(mv: f64, gain: f64) -> f64 {
    w_drive_hz(mv, gain, SENSOR_HZ)
}

/// Bio overrides of a graded (non-spiking, transmitter-releasing) cell type.
pub fn graded(tau_ms: f64, release_hz: f64, tonic: f64) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("graded_enabled".into(), json!(true));
    m.insert("graded_tau_ms".into(), json!(tau_ms));
    m.insert("graded_release_max_hz".into(), json!(release_hz));
    m.insert("graded_input_resistance".into(), json!(5.0));
    m.insert("tonic_current".into(), json!(tonic));
    m
}

/// Bio overrides of a spiking cell type with an Izhikevich preset
/// (RS, IB, CH, FS, LTS, RZ, TC).
///
/// Designed drive weights ([`w_drive`]) are calibrated on the runtime's
/// first-order AMPA/GABA kernels, so designed spiking cells are
/// calibration-exact like the graded ones ([`exact`]: no NMDA component, no
/// generic active-dendrite plateau, adaptive threshold or depression), as
/// in `scripts/aarnn_circuit.py` (`nmda_ratio` 0, `exact_cells`). The
/// template's defaults (NMDA 0.25 at 100 ms, a 350 ms dendritic plateau)
/// would add slow excitation that the weights do not account for and smear
/// the millisecond timing that motion and looming detection rely on. Cells
/// added by growth keep the template biology.
pub fn spiking(preset: &str, tonic: f64) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("graded_enabled".into(), json!(false));
    m.insert("izh_preset".into(), json!(preset));
    m.insert("tonic_current".into(), json!(tonic));
    exact(m)
}

/// Tonic current (mV/ms) holding a graded cell at release fraction `target`
/// of its range (rest -70, half -50, slope 5, reversal 0 mV; input resistance
/// 5). Ported from `release_tonic` in `scripts/aarnn_circuit.py`.
pub fn release_tonic(target: f64) -> f64 {
    let base = 1.0 / (1.0 + ((-70.0f64 + 50.0) / -5.0).exp());
    let s = (base + target.clamp(0.0, 0.999) * (1.0 - base)).clamp(1e-9, 1.0 - 1e-9);
    let v = -50.0 + 5.0 * (s / (1.0 - s)).ln();
    let g = (v + 70.0) / (0.0 - v);
    g * 70.0 / 5.0
}

fn logistic(x: f64) -> f64 {
    1.0 / (1.0 + (-x.clamp(-60.0, 60.0)).exp())
}

/// Steady-state release (0..1) of a graded cell with the default biology
/// under a constant net input `current` (mV/ms), relaxing from `start_mv`
/// (for a bistable cell the start picks the branch). Port of
/// `steady_release` in `scripts/aarnn_circuit.py` (mirrors the runtime's
/// graded kernel).
pub fn steady_release(current: f64, plateau_mv: f64, start_mv: f64) -> f64 {
    let (v_rest, resistance) = (-70.0, 5.0);
    let e = if current >= 0.0 { 0.0 } else { -80.0 };
    let g = resistance * current.abs()
        / if current >= 0.0 {
            e - v_rest
        } else {
            v_rest + 80.0
        };
    let base_p = logistic((v_rest + 55.0) / 3.0);
    let mut v = start_mv;
    for _ in 0..4000 {
        let p = if plateau_mv > 0.0 {
            plateau_mv * (logistic((v + 55.0) / 3.0) - base_p)
        } else {
            0.0
        };
        let target = (v_rest + p + g * e) / (1.0 + g);
        v += 0.2 * (target - v);
    }
    let base = logistic(-4.0);
    ((logistic((v + 50.0) / 5.0) - base) / (1.0 - base)).clamp(0.0, 1.0)
}

/// Input currents (lower, upper knee) between which a plateau cell is
/// bistable (port of `bistable_band`).
pub fn bistable_band(plateau_mv: f64) -> (f64, f64) {
    let grid = (0..=1000).map(|i| i as f64 * 0.01);
    let up = grid
        .clone()
        .find(|&x| steady_release(x, plateau_mv, -70.0) > 0.3)
        .unwrap_or(10.0);
    let down = grid
        .into_iter()
        .find(|&x| steady_release(x, plateau_mv, -20.0) > 0.3)
        .unwrap_or(0.0);
    (down, up)
}

/// d(release)/d(input current) at release fraction `r` ((mV/ms)^-1).
pub fn release_slope(r: f64) -> f64 {
    let i = release_tonic(r.clamp(0.02, 0.98));
    (steady_release(i + 0.05, 0.0, -70.0) - steady_release(i - 0.05, 0.0, -70.0)) / 0.1
}

/// Bio fields that make a graded cell follow the design equations exactly
/// (no active-dendrite gain, adaptive threshold or STP), for calibrated
/// motor and integrator cells.
pub fn exact(mut bio: Map<String, Value>) -> Map<String, Value> {
    bio.insert("dendritic_active_enabled".into(), json!(false));
    bio.insert("adaptive_threshold_enabled".into(), json!(false));
    bio.insert("stp_enabled".into(), json!(false));
    bio.insert("nmda_ratio".into(), json!(0.0));
    bio
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Cell {
    pub name: String,
    #[serde(rename = "type")]
    pub ty: String,
    pub region: String,
    pub pos: [f64; 3],
    /// Free attributes (az_deg, el_deg, orientation, polarity, side, ...).
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub attrs: Map<String, Value>,
}

impl Cell {
    pub fn attr_f64(&self, key: &str) -> Option<f64> {
        self.attrs.get(key).and_then(Value::as_f64)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Sensor {
    pub label: String,
    /// vision, audition, olfaction, echolocation, touch, ...
    pub modality: String,
    /// How the body produces the value: "photoreceptor", "periphery_population", ...
    pub kind: String,
    #[serde(default)]
    pub spec: Value,
}

/// A port of a shared integration centre (see [`crate::hubs`]).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HubPort {
    pub cell: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub az_deg: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub el_deg: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Edge {
    pub pre: String,
    pub post: String,
    pub w: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct FragmentFile {
    schema: String,
    types: BTreeMap<String, Map<String, Value>>,
    cells: Vec<Cell>,
    sensors: Vec<Sensor>,
    sense: Vec<Edge>,
    syn: Vec<Edge>,
    gaps: Vec<Edge>,
    motor: Vec<Edge>,
    hubs: BTreeMap<String, Vec<HubPort>>,
    meta: Map<String, Value>,
}

/// A piece of designed circuit; see the module documentation.
#[derive(Debug, Clone, Default)]
pub struct Fragment {
    pub types: BTreeMap<String, Map<String, Value>>,
    pub cells: Vec<Cell>,
    index: HashMap<String, usize>,
    pub sensors: Vec<Sensor>,
    sensor_index: HashMap<String, usize>,
    sense: BTreeMap<(String, String), f64>,
    syn: BTreeMap<(String, String), f64>,
    gaps: BTreeMap<(String, String), f64>,
    motor: BTreeMap<(String, String), f64>,
    pub hubs: BTreeMap<String, Vec<HubPort>>,
    pub meta: Map<String, Value>,
}

impl Fragment {
    pub fn new() -> Self {
        Self::default()
    }

    /// Declares (or replaces) a cell type's bio overrides.
    pub fn ty(&mut self, name: &str, bio: Map<String, Value>) -> String {
        self.types.insert(name.to_string(), bio);
        name.to_string()
    }

    pub fn has_cell(&self, name: &str) -> bool {
        self.index.contains_key(name)
    }

    pub fn cell_ref(&self, name: &str) -> Option<&Cell> {
        self.index.get(name).map(|&i| &self.cells[i])
    }

    /// Adds a cell. Panics on a duplicate name or an unknown type: both are
    /// generator bugs, never input errors.
    pub fn cell(
        &mut self,
        name: impl Into<String>,
        ty: &str,
        region: &str,
        pos: [f64; 3],
        attrs: Map<String, Value>,
    ) -> String {
        let name = name.into();
        assert!(self.types.contains_key(ty), "unknown cell type {ty}");
        assert!(!self.index.contains_key(&name), "duplicate cell {name}");
        self.index.insert(name.clone(), self.cells.len());
        self.cells.push(Cell {
            name: name.clone(),
            ty: ty.to_string(),
            region: region.to_string(),
            pos,
            attrs,
        });
        name
    }

    pub fn sensor(
        &mut self,
        label: impl Into<String>,
        modality: &str,
        kind: &str,
        spec: Value,
    ) -> String {
        let label = label.into();
        assert!(
            !self.sensor_index.contains_key(&label),
            "duplicate sensor {label}"
        );
        self.sensor_index.insert(label.clone(), self.sensors.len());
        self.sensors.push(Sensor {
            label: label.clone(),
            modality: modality.to_string(),
            kind: kind.to_string(),
            spec,
        });
        label
    }

    pub fn has_sensor(&self, label: &str) -> bool {
        self.sensor_index.contains_key(label)
    }

    /// Sensory projection (summed with any existing one).
    pub fn sense(&mut self, sensor: &str, post: &str, w: f64) {
        assert!(
            self.sensor_index.contains_key(sensor),
            "unknown sensor {sensor}"
        );
        assert!(self.index.contains_key(post), "unknown target {post}");
        *self
            .sense
            .entry((sensor.to_string(), post.to_string()))
            .or_default() += w;
    }

    /// Chemical synapse pre -> post (summed with any existing one).
    pub fn connect(&mut self, pre: &str, post: &str, w: f64) {
        assert!(
            self.index.contains_key(pre),
            "unknown presynaptic cell {pre}"
        );
        assert!(self.index.contains_key(post), "unknown target {post}");
        if pre == post {
            return;
        }
        *self
            .syn
            .entry((pre.to_string(), post.to_string()))
            .or_default() += w;
    }

    /// Multiplies every chemical synapse from cells of type `pre_ty` onto
    /// cells of type `post_ty` by `k` (`pre_ty` "sensor" scales sensory
    /// projections). Returns the number of synapses changed. Used by
    /// calibration probes to retune a pathway stage without rebuilding.
    pub fn scale_weights(&mut self, pre_ty: &str, post_ty: &str, k: f64) -> usize {
        let ty = |name: &str| self.index.get(name).map(|&i| self.cells[i].ty.as_str());
        let mut n = 0;
        if pre_ty == "sensor" {
            for ((_, post), w) in self.sense.iter_mut() {
                if ty(post) == Some(post_ty) {
                    *w *= k;
                    n += 1;
                }
            }
        } else {
            for ((pre, post), w) in self.syn.iter_mut() {
                if ty(pre) == Some(pre_ty) && ty(post) == Some(post_ty) {
                    *w *= k;
                    n += 1;
                }
            }
        }
        n
    }

    /// Electrical synapse (symmetric).
    pub fn gap(&mut self, a: &str, b: &str, g: f64) {
        assert!(
            self.index.contains_key(a) && self.index.contains_key(b),
            "unknown gap cell"
        );
        if a == b {
            return;
        }
        let key = if a < b {
            (a.to_string(), b.to_string())
        } else {
            (b.to_string(), a.to_string())
        };
        *self.gaps.entry(key).or_default() += g;
    }

    /// Projection from a cell onto one of the body's motor outputs.
    pub fn motor(&mut self, pre: &str, output: &str, w: f64) {
        assert!(self.index.contains_key(pre), "unknown motor source {pre}");
        *self
            .motor
            .entry((pre.to_string(), output.to_string()))
            .or_default() += w;
    }

    pub fn hub_add(&mut self, hub: &str, port: HubPort) {
        self.hubs.entry(hub.to_string()).or_default().push(port);
    }

    pub fn hub(&self, hub: &str) -> &[HubPort] {
        self.hubs.get(hub).map(Vec::as_slice).unwrap_or(&[])
    }

    pub fn sense_edges(&self) -> impl Iterator<Item = (&str, &str, f64)> {
        self.sense
            .iter()
            .map(|((a, b), w)| (a.as_str(), b.as_str(), *w))
    }

    pub fn syn_edges(&self) -> impl Iterator<Item = (&str, &str, f64)> {
        self.syn
            .iter()
            .map(|((a, b), w)| (a.as_str(), b.as_str(), *w))
    }

    pub fn gap_edges(&self) -> impl Iterator<Item = (&str, &str, f64)> {
        self.gaps
            .iter()
            .map(|((a, b), w)| (a.as_str(), b.as_str(), *w))
    }

    pub fn motor_edges(&self) -> impl Iterator<Item = (&str, &str, f64)> {
        self.motor
            .iter()
            .map(|((a, b), w)| (a.as_str(), b.as_str(), *w))
    }

    pub fn syn_weight(&self, pre: &str, post: &str) -> Option<f64> {
        self.syn.get(&(pre.to_string(), post.to_string())).copied()
    }

    /// Cells whose name starts with `prefix`, in insertion order.
    pub fn cells_with_prefix<'a>(&'a self, prefix: &'a str) -> impl Iterator<Item = &'a Cell> + 'a {
        self.cells
            .iter()
            .filter(move |c| c.name.starts_with(prefix))
    }

    /// Number of cells per `{modality}.{region}.{cell_type}` stage.
    pub fn stage_counts(&self) -> BTreeMap<String, usize> {
        let mut out = BTreeMap::new();
        for c in &self.cells {
            let stage = c.name.rsplitn(2, '.').nth(1).unwrap_or(&c.name).to_string();
            *out.entry(stage).or_default() += 1;
        }
        out
    }

    pub fn synapse_count(&self) -> usize {
        self.syn.len() + self.sense.len() + self.motor.len()
    }

    /// Merges another fragment. Types with the same name must have the same
    /// overrides; cells and sensors must not repeat.
    pub fn merge(&mut self, other: Fragment) -> Result<(), String> {
        for (name, bio) in other.types {
            match self.types.get(&name) {
                Some(mine) if *mine != bio => {
                    return Err(format!("type {name} differs between fragments"));
                }
                _ => {
                    self.types.insert(name, bio);
                }
            }
        }
        for c in other.cells {
            if self.index.contains_key(&c.name) {
                return Err(format!("duplicate cell {}", c.name));
            }
            self.index.insert(c.name.clone(), self.cells.len());
            self.cells.push(c);
        }
        for s in other.sensors {
            if let Some(&i) = self.sensor_index.get(&s.label) {
                if self.sensors[i] != s {
                    return Err(format!("sensor {} differs between fragments", s.label));
                }
                continue;
            }
            self.sensor_index
                .insert(s.label.clone(), self.sensors.len());
            self.sensors.push(s);
        }
        for (k, w) in other.sense {
            *self.sense.entry(k).or_default() += w;
        }
        for (k, w) in other.syn {
            *self.syn.entry(k).or_default() += w;
        }
        for (k, w) in other.gaps {
            *self.gaps.entry(k).or_default() += w;
        }
        for (k, w) in other.motor {
            *self.motor.entry(k).or_default() += w;
        }
        for (k, ports) in other.hubs {
            self.hubs.entry(k).or_default().extend(ports);
        }
        for (k, v) in other.meta {
            match self.meta.get_mut(&k) {
                Some(Value::Array(a)) => {
                    if let Value::Array(b) = v {
                        a.extend(b);
                    }
                }
                Some(Value::Object(a)) => {
                    if let Value::Object(b) = v {
                        a.extend(b);
                    }
                }
                Some(_) => {}
                None => {
                    self.meta.insert(k, v);
                }
            }
        }
        Ok(())
    }

    /// Every edge refers to a known cell, sensor or (for motor edges) a
    /// non-empty output label; every weight is finite.
    pub fn validate(&self) -> Result<(), String> {
        for ((a, b), w) in self.syn.iter().chain(self.gaps.iter()) {
            if !self.index.contains_key(a) || !self.index.contains_key(b) {
                return Err(format!("edge {a} -> {b} names an unknown cell"));
            }
            if !w.is_finite() {
                return Err(format!("edge {a} -> {b} has weight {w}"));
            }
        }
        for ((s, c), w) in &self.sense {
            if !self.sensor_index.contains_key(s) || !self.index.contains_key(c) || !w.is_finite() {
                return Err(format!("sensory edge {s} -> {c} is invalid"));
            }
        }
        for ((c, o), w) in &self.motor {
            if !self.index.contains_key(c) || o.is_empty() || !w.is_finite() {
                return Err(format!("motor edge {c} -> {o} is invalid"));
            }
        }
        for c in &self.cells {
            if !self.types.contains_key(&c.ty) {
                return Err(format!("cell {} has unknown type {}", c.name, c.ty));
            }
            if c.pos.iter().any(|x| !x.is_finite()) {
                return Err(format!("cell {} has a non-finite position", c.name));
            }
        }
        Ok(())
    }

    pub fn to_json(&self) -> Value {
        let edges = |m: &BTreeMap<(String, String), f64>| -> Vec<Edge> {
            m.iter()
                .map(|((a, b), w)| Edge {
                    pre: a.clone(),
                    post: b.clone(),
                    w: *w,
                })
                .collect()
        };
        serde_json::to_value(FragmentFile {
            schema: SCHEMA.to_string(),
            types: self.types.clone(),
            cells: self.cells.clone(),
            sensors: self.sensors.clone(),
            sense: edges(&self.sense),
            syn: edges(&self.syn),
            gaps: edges(&self.gaps),
            motor: edges(&self.motor),
            hubs: self.hubs.clone(),
            meta: self.meta.clone(),
        })
        .expect("fragment serialises")
    }

    pub fn from_json(v: Value) -> Result<Self, String> {
        let f: FragmentFile = serde_json::from_value(v).map_err(|e| e.to_string())?;
        if f.schema != SCHEMA {
            return Err(format!("schema {} is not {SCHEMA}", f.schema));
        }
        let mut out = Fragment {
            types: f.types,
            meta: f.meta,
            hubs: f.hubs,
            ..Default::default()
        };
        for c in f.cells {
            out.index.insert(c.name.clone(), out.cells.len());
            out.cells.push(c);
        }
        for s in f.sensors {
            out.sensor_index.insert(s.label.clone(), out.sensors.len());
            out.sensors.push(s);
        }
        let put = |m: &mut BTreeMap<(String, String), f64>, e: Vec<Edge>| {
            for x in e {
                *m.entry((x.pre, x.post)).or_default() += x.w;
            }
        };
        put(&mut out.sense, f.sense);
        put(&mut out.syn, f.syn);
        put(&mut out.gaps, f.gaps);
        put(&mut out.motor, f.motor);
        out.validate()?;
        Ok(out)
    }
}

/// Small attribute-map builder: `attrs(&[("az_deg", json!(3.0))])`.
pub fn attrs(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weights_follow_the_design_kernel() {
        // drive_weight(10, 1) = 10 / (0.02 * 5.52) in scripts/aarnn_circuit.py
        assert!((w_drive(10.0, 1.0) - 10.0 / (0.02 * 5.52)).abs() < 1e-12);
        // Inhibition uses the same (AMPA) step sum: designed types carry
        // DESIGN_GABA_TAU_MS, so their GABA kernel sums to KERNEL_EXC too.
        assert!((w_sensor(-5.0, 1.0) + 5.0 / (0.5 * 5.52)).abs() < 1e-12);
        // release_tonic(0.5) = 5.670768145106557 in the Python builder
        let t = release_tonic(0.5);
        assert!((t - 5.670768145106557).abs() < 1e-9, "{t}");
        assert!(release_tonic(0.0) < 0.2);
        // Python: steady_release(release_tonic(0.5)) ~ 0.5
        assert!((steady_release(release_tonic(0.5), 0.0, -70.0) - 0.5).abs() < 0.02);
        // Python: bistable_band(22) ~ (0.46, 1.56)
        let (lo, hi) = bistable_band(22.0);
        assert!(
            (lo - 0.46).abs() < 0.03 && (hi - 1.56).abs() < 0.03,
            "{lo} {hi}"
        );
        assert!(release_slope(0.5) > 0.0);
    }

    #[test]
    fn merge_round_trip_and_validation() {
        let mut a = Fragment::new();
        a.ty("T", graded(30.0, 20.0, 0.0));
        a.cell("vis.retina.hc.0", "T", "retina", [0.0; 3], Map::new());
        a.cell(
            "vis.retina.hc.1",
            "T",
            "retina",
            [0.1, 0.0, 0.0],
            Map::new(),
        );
        a.sensor(
            "Cam.cone_L.0000",
            "vision",
            "photoreceptor",
            json!({"az_deg": 0.0}),
        );
        a.sense("Cam.cone_L.0000", "vis.retina.hc.0", 1.0);
        a.connect("vis.retina.hc.0", "vis.retina.hc.1", 2.0);
        a.connect("vis.retina.hc.0", "vis.retina.hc.1", 1.0);
        a.gap("vis.retina.hc.1", "vis.retina.hc.0", 0.5);
        a.motor("vis.retina.hc.1", "HeadYaw", 3.0);
        assert_eq!(
            a.syn_weight("vis.retina.hc.0", "vis.retina.hc.1"),
            Some(3.0)
        );
        let mut b = Fragment::new();
        b.ty("T", graded(30.0, 20.0, 0.0));
        b.cell("aud.ic.space.0", "T", "ic", [0.0; 3], Map::new());
        a.merge(b.clone()).unwrap();
        assert!(a.merge(b).is_err(), "duplicate cells must be refused");
        let back = Fragment::from_json(a.to_json()).unwrap();
        assert_eq!(back.cells.len(), 3);
        assert_eq!(back.gap_edges().count(), 1);
        assert_eq!(back.stage_counts()["vis.retina.hc"], 2);
        let mut c = Fragment::new();
        c.ty("T", graded(10.0, 20.0, 0.0));
        assert!(
            back.clone().merge(c).is_err(),
            "conflicting type overrides must be refused"
        );
    }
}
