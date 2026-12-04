// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Resource estimator (AMES module `resource-estimator`).
//!
//! Partitions a circuit onto devices, counts on-chip resources and the I/O
//! that partitioning creates (inter-chip analogue links, DAC/ADC crossings
//! between FPAA and FPGA, event lines, spike outputs), and estimates power,
//! energy per biological second, timing resolution and hardware cost. It
//! also covers the time-multiplexing categories (spec section 4) and the
//! capacity extrapolation method (spec section 5).
//!
//! Capacity is never "advertised CABs": it is how many *validated*
//! structures one device holds, derived from a circuit that passed the
//! fidelity evaluator.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::circuit_ir::{Circuit, Domain, EventPath, Primitive};
use crate::fpaa_resource_model::{DeviceModel, FpaaDevice, Usage};

/// Energy and cost of the parts AMES does not model from a datasheet. All
/// ASSUMED placeholders; measured values replace them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnergyModel {
    /// One CPU core running the digital reference (W).
    pub cpu_core_w: f64,
    /// Static power of a small FPGA (iCE40/ECP5 class) (W).
    pub fpga_static_w: f64,
    /// Energy per digital state update (J).
    pub fpga_j_per_update: f64,
    pub fpga_cost_usd: f64,
    /// FPGA logic per digital block (LUT4 equivalents) and capacity.
    pub fpga_luts_per_block: f64,
    pub fpga_lut_capacity: f64,
}

impl Default for EnergyModel {
    fn default() -> Self {
        Self {
            cpu_core_w: 10.0,
            fpga_static_w: 0.05,
            fpga_j_per_update: 50.0e-12,
            fpga_cost_usd: 10.0,
            fpga_luts_per_block: 200.0,
            fpga_lut_capacity: 5280.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChipUsage {
    pub chip: u32,
    pub usage: Usage,
    pub blocks: Vec<String>,
    pub violations: Vec<String>,
    pub power_w: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Timing {
    /// Comparator (spike detection) clock period in biological ms.
    pub comparator_period_bio_ms: f64,
    /// Slowest analogue clock period in biological ms.
    pub slowest_clock_bio_ms: f64,
    /// Event scheduling resolution in biological ms.
    pub event_resolution_bio_ms: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResourceEstimate {
    pub device: String,
    pub chips: u32,
    pub per_chip: Vec<ChipUsage>,
    pub feasible: bool,
    pub violations: Vec<String>,
    pub total: Usage,
    /// Sum over chips of the largest resource fraction used.
    pub device_equivalents: f64,
    pub digital_blocks: u32,
    pub fpga_fraction: f64,
    pub fpga_updates_per_bio_s: f64,
    /// All chips active (W).
    pub fpaa_power_w: f64,
    pub time_scale: f64,
    /// FPAA + FPGA energy per biological second (J), chips active only
    /// for `time_scale` of each wall second.
    pub energy_j_per_bio_s: f64,
    pub timing: Timing,
    pub cost_usd: f64,
    /// Analogue outputs a hardware-in-the-loop measurement of every
    /// membrane would need (soma + each dendritic node).
    pub probe_outputs_for_validation: u32,
}

/// Partition key: blocks of one circuit node (and its synapses / active
/// dendrite) stay together; soma blocks form their own group.
fn group_key(c: &Circuit, i: usize) -> String {
    let id = c.blocks[i].id.as_bytes();
    // Node names are `n<group>_<chunk>` preceded by `_`.
    for p in 0..id.len() {
        if id[p] != b'n' || p == 0 || id[p - 1] != b'_' {
            continue;
        }
        let digits = |from: usize| {
            let mut e = from;
            while e < id.len() && id[e].is_ascii_digit() {
                e += 1;
            }
            e
        };
        let a_end = digits(p + 1);
        if a_end == p + 1 || a_end >= id.len() || id[a_end] != b'_' {
            continue;
        }
        let b_end = digits(a_end + 1);
        if b_end == a_end + 1 {
            continue;
        }
        let a = std::str::from_utf8(&id[p + 1..a_end]).unwrap_or("0");
        let b = std::str::from_utf8(&id[a_end + 1..b_end]).unwrap_or("0");
        return format!("n{a:0>3}_{b:0>3}");
    }
    "soma".into()
}

fn fits(u: &Usage, d: &DeviceModel) -> bool {
    u.opamps <= d.opamps
        && u.comparators <= d.comparators
        && u.caps <= d.caps
        && u.sars <= d.sars
        && u.luts <= d.luts
}

pub fn estimate(
    circuit: &Circuit,
    device: &dyn FpaaDevice,
    energy: &EnergyModel,
    max_chips: u32,
) -> ResourceEstimate {
    let d = device.model();
    let n = circuit.blocks.len();
    let usage: Vec<Usage> = (0..n).map(|i| device.block_usage(circuit, i)).collect();
    // Groups in deterministic order: soma first, then nodes by name.
    let mut groups: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for i in 0..n {
        if circuit.blocks[i].domain.is_analogue() {
            groups.entry(group_key(circuit, i)).or_default().push(i);
        }
    }
    let mut order: Vec<String> = groups.keys().cloned().collect();
    order.sort_by_key(|k| (k != "soma", k.clone()));
    let mut chip_of = vec![u32::MAX; n];
    let mut chips: Vec<Usage> = vec![Usage::default()];
    for key in &order {
        let blocks = &groups[key];
        let mut gu = Usage::default();
        for &i in blocks {
            gu += usage[i];
        }
        let cur = chips.len() - 1;
        let mut trial = chips[cur];
        trial += gu;
        if fits(&trial, d) {
            chips[cur] = trial;
            for &i in blocks {
                chip_of[i] = cur as u32;
            }
            continue;
        }
        let mut whole = gu;
        whole += Usage::default();
        if fits(&whole, d) {
            chips.push(gu);
            let c = chips.len() - 1;
            for &i in blocks {
                chip_of[i] = c as u32;
            }
            continue;
        }
        // Group larger than a chip: place block by block.
        for &i in blocks {
            let c = chips.len() - 1;
            let mut t = chips[c];
            t += usage[i];
            if fits(&t, d) {
                chips[c] = t;
                chip_of[i] = c as u32;
            } else {
                chips.push(usage[i]);
                chip_of[i] = (chips.len() - 1) as u32;
            }
        }
    }
    if chips.len() > 1 && chips[0] == Usage::default() {
        // Only digital blocks before the first group; nothing to remove.
    }
    // I/O created by the partition.
    let nc = chips.len();
    let mut ain: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); nc];
    // Outputs are counted per signal leaving a chip (one output pin can
    // fan out to several chips); inputs per signal arriving.
    let mut aout: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); nc];
    let mut link = |src: usize, dst: usize| {
        let (sa, da) = (
            circuit.blocks[src].domain.is_analogue(),
            circuit.blocks[dst].domain.is_analogue(),
        );
        match (sa, da) {
            (true, true) => {
                let (cs, cd) = (chip_of[src], chip_of[dst]);
                if cs != cd && cs != u32::MAX && cd != u32::MAX {
                    aout[cs as usize].insert(src);
                    ain[cd as usize].insert(src);
                }
            }
            (false, true) => {
                // DAC into the FPAA.
                if chip_of[dst] != u32::MAX {
                    ain[chip_of[dst] as usize].insert(src);
                }
            }
            (true, false) => {
                // ADC out of the FPAA.
                if chip_of[src] != u32::MAX {
                    aout[chip_of[src] as usize].insert(src);
                }
            }
            (false, false) => {}
        }
    };
    for (dst, b) in circuit.blocks.iter().enumerate() {
        for t in &b.inputs {
            if t.from != dst {
                link(t.from, dst);
            }
        }
    }
    for e in &circuit.events {
        if let Some(g) = e.gate {
            link(g, e.block);
        }
    }
    let mut ev_lines = vec![BTreeSet::new(); nc];
    for e in &circuit.events {
        if circuit.blocks[e.block].domain.is_analogue() && chip_of[e.block] != u32::MAX {
            ev_lines[chip_of[e.block] as usize].insert(e.block);
        }
    }
    let spike_chip = chip_of[circuit.probes.spike];
    let mut per_chip = Vec::new();
    let mut violations = Vec::new();
    let mut total = Usage::default();
    let mut power = 0.0;
    let mut deq = 0.0;
    for c in 0..nc {
        let mut u = chips[c];
        u.analog_io = (ain[c].len() + aout[c].len()) as u32;
        u.digital_io = ev_lines[c].len() as u32 + u32::from(spike_chip == c as u32);
        let v = u.violations(d);
        for x in &v {
            violations.push(format!("chip {c}: {x}"));
        }
        let p = device.power_w(u.opamps + u.analog_io);
        power += p;
        deq += u.max_fraction(d);
        total += u;
        per_chip.push(ChipUsage {
            chip: c as u32,
            usage: u,
            blocks: (0..n)
                .filter(|&i| chip_of[i] == c as u32)
                .map(|i| circuit.blocks[i].id.clone())
                .collect(),
            violations: v,
            power_w: p,
        });
    }
    if nc as u32 > max_chips {
        violations.push(format!("needs {nc} chips; the budget is {max_chips}"));
    }
    for con in &circuit.constraints {
        if con.kind == "clock-violation" {
            violations.push(format!("clock: {}", con.detail));
        }
    }
    let ts = circuit.time_scale;
    let mut digital_blocks = 0u32;
    let mut updates = 0.0;
    for b in &circuit.blocks {
        if let Domain::Digital { period_ms, .. } = b.domain {
            digital_blocks += 1;
            updates += 1000.0 / period_ms;
        }
    }
    total.digital_blocks = digital_blocks;
    let fpga_fraction =
        f64::from(digital_blocks) * energy.fpga_luts_per_block / energy.fpga_lut_capacity;
    if fpga_fraction > 1.0 {
        violations.push(format!(
            "digital blocks need {:.1} FPGAs of the assumed size",
            fpga_fraction
        ));
    }
    let any_fpga = digital_blocks > 0
        || circuit
            .events
            .iter()
            .any(|e| matches!(e.path, EventPath::Fpga { .. }));
    let fpga_energy = if any_fpga {
        energy.fpga_static_w * ts + updates * energy.fpga_j_per_update
    } else {
        0.0
    };
    let clock_bio = |f: f64| 1000.0 / (f * ts);
    let comparator_period_bio_ms = match circuit.blocks[circuit.probes.spike].domain {
        Domain::Analogue { clock } => circuit
            .clocks
            .get(usize::from(clock))
            .map(|c| clock_bio(c.f_hw_hz))
            .unwrap_or(0.0),
        Domain::Digital { period_ms, .. } => period_ms,
    };
    let slowest = circuit
        .clocks
        .iter()
        .map(|c| clock_bio(c.f_hw_hz))
        .fold(0.0, f64::max);
    let event_res = circuit
        .events
        .iter()
        .map(|e| match e.path {
            EventPath::Host { resolution_hw_s } | EventPath::Fpga { resolution_hw_s } => {
                resolution_hw_s / ts * 1000.0
            }
        })
        .fold(0.0, f64::max);
    let nodes = circuit
        .blocks
        .iter()
        .filter(|b| {
            matches!(b.role, crate::circuit_ir::BioRole::DendriticMembrane { .. })
                && b.prim.is_integrator()
        })
        .count() as u32;
    let analogue_any = circuit.blocks.iter().any(|b| b.domain.is_analogue());
    let chips_used = if analogue_any { nc as u32 } else { 0 };
    ResourceEstimate {
        device: d.name.clone(),
        chips: chips_used,
        feasible: violations.is_empty(),
        violations,
        per_chip,
        total,
        device_equivalents: deq,
        digital_blocks,
        fpga_fraction,
        fpga_updates_per_bio_s: updates,
        fpaa_power_w: power,
        time_scale: ts,
        energy_j_per_bio_s: power * ts + fpga_energy,
        timing: Timing {
            comparator_period_bio_ms,
            slowest_clock_bio_ms: slowest,
            event_resolution_bio_ms: event_res,
        },
        cost_usd: f64::from(chips_used) * d.unit_cost_usd
            + if any_fpga { energy.fpga_cost_usd } else { 0.0 },
        probe_outputs_for_validation: 1 + nodes,
    }
}

/// Instances of a single-chip circuit that fit one device (resource-ratio
/// bound; I/O included). `None` when the circuit needs more than one chip.
pub fn instances_per_chip(est: &ResourceEstimate, d: &DeviceModel) -> Option<u32> {
    if est.chips != 1 {
        return None;
    }
    let u = est.per_chip[0].usage;
    let ratio = |cap: u32, used: u32| if used == 0 { u32::MAX } else { cap / used };
    Some(
        [
            ratio(d.opamps, u.opamps),
            ratio(d.comparators, u.comparators),
            ratio(d.caps, u.caps),
            ratio(d.sars, u.sars),
            ratio(d.luts, u.luts),
            ratio(d.analog_io, u.analog_io),
            ratio(d.digital_io, u.digital_io),
            ratio(d.io_cells, u.analog_io + u.digital_io.div_ceil(2)),
        ]
        .into_iter()
        .min()
        .unwrap_or(0),
    )
}

/// Spec section 4: what each operating category costs for a circuit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MultiplexAnalysis {
    pub category: String,
    pub feasible: bool,
    /// Structures one physical circuit can represent in real time.
    pub structures_per_circuit: f64,
    pub overhead_fraction: f64,
    /// Added latency for interactions between multiplexed structures (bio ms).
    pub interaction_latency_ms: f64,
    pub notes: Vec<String>,
}

/// Assumptions for state capture/restore when one circuit is shared.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MultiplexAssumptions {
    /// External ADC conversion per state variable (hardware s). ASSUMED.
    pub capture_s_per_state: f64,
    /// Restore settle per state variable, in clock periods. ASSUMED.
    pub restore_periods_per_state: f64,
    /// Biological time slice per structure (ms).
    pub slice_ms: f64,
}

impl Default for MultiplexAssumptions {
    fn default() -> Self {
        Self {
            capture_s_per_state: 2.0e-6,
            restore_periods_per_state: 10.0,
            slice_ms: 1.0,
        }
    }
}

pub fn multiplex_analysis(
    circuit: &Circuit,
    est: &ResourceEstimate,
    d: &DeviceModel,
    a: &MultiplexAssumptions,
) -> Vec<MultiplexAnalysis> {
    let ts = circuit.time_scale;
    let states = circuit
        .blocks
        .iter()
        .filter(|b| b.domain.is_analogue() && matches!(b.prim, Primitive::Integrator { .. }))
        .count() as f64;
    let slowest_clock_hw = circuit
        .clocks
        .iter()
        .map(|c| 1.0 / c.f_hw_hz)
        .fold(0.0, f64::max);
    let io = f64::from(d.analog_io.max(1)) * f64::from(est.chips.max(1));
    // One swap: parameter reconfiguration + capture + restore, with the
    // available analogue I/O used in parallel.
    let swap_hw_s = d.reconfig_full_s
        + (states / io).ceil()
            * (a.capture_s_per_state + a.restore_periods_per_state * slowest_clock_hw);
    let swaps_per_bio_s = 1000.0 / a.slice_ms;
    // Each structure needs time_scale of hardware time per bio second plus
    // its swaps; real time allows 1 s of hardware time per bio second.
    let per_structure = ts + swaps_per_bio_s * swap_hw_s;
    let m = if per_structure > 0.0 {
        1.0 / per_structure
    } else {
        0.0
    };
    vec![
        MultiplexAnalysis {
            category: "dedicated-continuous".into(),
            feasible: est.feasible,
            structures_per_circuit: 1.0,
            overhead_fraction: 0.0,
            interaction_latency_ms: 0.0,
            notes: vec!["the circuit permanently represents one structure".into()],
        },
        MultiplexAnalysis {
            category: "reconfigurable-persistent".into(),
            feasible: est.feasible,
            structures_per_circuit: 1.0,
            overhead_fraction: (swaps_per_bio_s * d.reconfig_param_s).min(1.0),
            interaction_latency_ms: d.reconfig_param_s / ts * 1000.0,
            notes: vec![
                "parameter updates through shadow SRAM take a few microseconds (AN309); state retention across an update is UNVERIFIED and must be measured".into(),
                "auto-nulled designs add ~60 ms after a reconfiguration (AN302)".into(),
            ],
        },
        MultiplexAnalysis {
            category: "time-multiplexed".into(),
            feasible: est.feasible && m >= 2.0,
            structures_per_circuit: m.max(0.0),
            overhead_fraction: if per_structure > 0.0 {
                swaps_per_bio_s * swap_hw_s / per_structure
            } else {
                0.0
            },
            interaction_latency_ms: a.slice_ms,
            notes: vec![
                format!(
                    "{states:.0} analogue state variables captured and restored through {io:.0} analogue I/O cells per swap; the AN231E04 has no direct integrator read/preload, so this needs an external ADC/DAC path (ASSUMED {:.1} us per capture)",
                    a.capture_s_per_state * 1e6
                ),
                "pays off only for accelerated circuits (time_scale << 1) whose structures tolerate one slice of interaction latency".into(),
            ],
        },
    ]
}

/// Spec section 5: devices for N structures at a measured per-device
/// capacity under a stated fidelity class. Never fixed counts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Extrapolation {
    pub fidelity_class: String,
    pub structures: f64,
    pub structures_per_device: f64,
    pub devices: f64,
    pub power_w: f64,
    pub energy_j_per_bio_s: f64,
    pub cost_usd: f64,
    pub caveats: Vec<String>,
}

pub fn extrapolate(
    fidelity_class: &str,
    structures: f64,
    structures_per_device: f64,
    power_per_device_w: f64,
    energy_per_structure_j: f64,
    unit_cost_usd: f64,
) -> Extrapolation {
    let devices = if structures_per_device > 0.0 {
        (structures / structures_per_device).ceil()
    } else {
        f64::MAX
    };
    Extrapolation {
        fidelity_class: fidelity_class.into(),
        structures,
        structures_per_device,
        devices,
        power_w: devices * power_per_device_w,
        energy_j_per_bio_s: structures * energy_per_structure_j,
        cost_usd: devices * unit_cost_usd,
        caveats: vec![
            "capacity comes from SIMULATED devices; hardware-in-the-loop measurement must replace it".into(),
            "excludes interconnect, routing between devices, host/FPGA event fabric and memory".into(),
            "valid only for structures equivalent to the measured reference".into(),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_keys() {
        let mut c: Circuit = serde_json::from_value(serde_json::json!({
            "schema": 1, "name": "x", "variant": "x", "reference_id": "", "time_scale": 1.0,
            "clocks": [], "blocks": [], "events": [], "currents": [],
            "probes": {"soma_v": 0, "spike": 0, "compartments": []},
            "constraints": [], "calibration": [], "digital_interfaces": [], "provenance": {}
        }))
        .unwrap();
        for id in [
            "V_n1_2",
            "tr_n1_2_Ampa",
            "v",
            "ADgain_n0_0",
            "hillock",
            "iE_soma",
        ] {
            c.blocks.push(crate::circuit_ir::Block {
                id: id.into(),
                role: crate::circuit_ir::BioRole::SomaMembrane,
                domain: Domain::Analogue { clock: 0 },
                prim: Primitive::Sum,
                inputs: vec![],
                constant: 0.0,
                scale: crate::circuit_ir::SignalScale {
                    units_per_volt: 1.0,
                    offset: 0.0,
                },
            });
        }
        assert_eq!(group_key(&c, 0), "n001_002");
        assert_eq!(group_key(&c, 1), "n001_002");
        assert_eq!(group_key(&c, 2), "soma");
        assert_eq!(group_key(&c, 3), "n000_000");
        assert_eq!(group_key(&c, 4), "soma");
        assert_eq!(group_key(&c, 5), "soma");
    }

    #[test]
    fn extrapolation_scales() {
        let e = extrapolate("biological-fidelity", 1e11, 0.25, 0.2, 1e-3, 39.0);
        assert_eq!(e.devices, 4e11);
        assert!(e.caveats.iter().any(|c| c.contains("SIMULATED")));
    }
}
