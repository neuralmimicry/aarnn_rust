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

/// How the FPGA realises the circuit's digital blocks. A design choice;
/// its figures are ASSUMED.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum FpgaArchitecture {
    /// One dedicated datapath per digital block (`fpga_luts_per_block`
    /// each).
    Dedicated,
    /// Shared multiply-accumulate lanes that update every block in turn
    /// within its period. It is bounded by throughput, the fixed datapath
    /// and state memory, not by the number of blocks.
    #[default]
    TimeMultiplexed,
}

/// Energy and cost of the parts AMES does not model from a datasheet. All
/// ASSUMED placeholders; measured values replace them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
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
    pub fpga_architecture: FpgaArchitecture,
    /// Time-multiplexed datapath (iCE40 UP5K class: 8 DSP multipliers,
    /// 1 Mbit SPRAM). ASSUMED.
    pub fpga_clock_hz: f64,
    pub fpga_mac_lanes: f64,
    /// Control, address generation and nonlinear tables (LUT4).
    pub fpga_shared_datapath_luts: f64,
    pub fpga_ram_bits: f64,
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
            fpga_architecture: FpgaArchitecture::default(),
            fpga_clock_hz: 48.0e6,
            fpga_mac_lanes: 4.0,
            fpga_shared_datapath_luts: 2000.0,
            fpga_ram_bits: 1_048_576.0,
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
    /// FPGAs of the assumed size used, for `EnergyModel::fpga_architecture`.
    pub fpga_fraction: f64,
    /// The same under each architecture, for comparison.
    #[serde(default)]
    pub fpga_fraction_dedicated: f64,
    #[serde(default)]
    pub fpga_fraction_time_multiplexed: f64,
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

/// The signals that can cross a chip boundary, built once per circuit so a
/// partition's I/O can be counted in O(edges).
struct IoGraph {
    /// Analogue source -> analogue destinations (deduplicated).
    analogue_fanout: Vec<(usize, Vec<usize>)>,
    /// Digital (FPGA) source -> analogue destinations: one DAC channel per
    /// destination chip.
    digital_fanout: Vec<(usize, Vec<usize>)>,
    /// Analogue blocks read by the FPGA: one ADC channel on their chip.
    read_by_digital: Vec<bool>,
    /// Of those, the ones with no analogue fan-out.
    adc_only: Vec<usize>,
    /// Analogue blocks that receive synaptic events: one event line each.
    event_targets: Vec<usize>,
    spike: usize,
}

impl IoGraph {
    fn new(circuit: &Circuit) -> Self {
        let n = circuit.blocks.len();
        let analogue = |i: usize| circuit.blocks[i].domain.is_analogue();
        let mut fan: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); n];
        let mut read_by_digital = vec![false; n];
        let mut link = |src: usize, dst: usize| match (analogue(src), analogue(dst)) {
            (_, true) => {
                fan[src].insert(dst);
            }
            (true, false) => read_by_digital[src] = true,
            (false, false) => {}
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
        let (mut analogue_fanout, mut digital_fanout) = (Vec::new(), Vec::new());
        for (src, dsts) in fan.into_iter().enumerate() {
            if dsts.is_empty() {
                continue;
            }
            let v = (src, dsts.into_iter().collect());
            if analogue(src) {
                analogue_fanout.push(v);
            } else {
                digital_fanout.push(v);
            }
        }
        let adc_only = (0..n)
            .filter(|&i| read_by_digital[i] && !analogue_fanout.iter().any(|(s, _)| *s == i))
            .collect();
        let event_targets: BTreeSet<usize> = circuit
            .events
            .iter()
            .map(|e| e.block)
            .filter(|&b| analogue(b))
            .collect();
        Self {
            analogue_fanout,
            digital_fanout,
            read_by_digital,
            adc_only,
            event_targets: event_targets.into_iter().collect(),
            spike: circuit.probes.spike,
        }
    }

    /// (analogue I/O, digital I/O) per chip. Outputs count once per signal
    /// leaving a chip (one output pin fans out); inputs once per signal
    /// arriving on a chip.
    fn count(&self, chip_of: &[u32], nc: usize) -> Vec<(u32, u32)> {
        let mut io = vec![(0u32, 0u32); nc];
        let mut seen = vec![usize::MAX; nc];
        let on = |c: u32| (c != u32::MAX).then_some(c as usize);
        for (src, dsts) in &self.analogue_fanout {
            let Some(cs) = on(chip_of[*src]) else {
                continue;
            };
            let mut leaves = self.read_by_digital[*src];
            for &dst in dsts {
                if let Some(cd) = on(chip_of[dst])
                    && cd != cs
                {
                    leaves = true;
                    if seen[cd] != *src {
                        seen[cd] = *src;
                        io[cd].0 += 1;
                    }
                }
            }
            if leaves {
                io[cs].0 += 1;
            }
        }
        for &i in &self.adc_only {
            if let Some(c) = on(chip_of[i]) {
                io[c].0 += 1;
            }
        }
        seen.fill(usize::MAX);
        for (src, dsts) in &self.digital_fanout {
            for &dst in dsts {
                if let Some(cd) = on(chip_of[dst])
                    && seen[cd] != *src
                {
                    seen[cd] = *src;
                    io[cd].0 += 1;
                }
            }
        }
        for &b in &self.event_targets {
            if let Some(c) = on(chip_of[b]) {
                io[c].1 += 1;
            }
        }
        if let Some(c) = on(chip_of[self.spike]) {
            io[c].1 += 1;
        }
        io
    }
}

/// I/O demand above what one chip offers (0 when the chip's I/O fits).
fn io_overflow((analogue, digital): (u32, u32), d: &DeviceModel) -> u32 {
    (analogue + digital.div_ceil(2)).saturating_sub(d.io_cells)
        + analogue.saturating_sub(d.analog_io)
        + digital.saturating_sub(d.digital_io)
}

/// Bumped when a change to partitioning, costing, circuit generation
/// (including the genes a search can draw) or the circuit simulator can
/// change a search's scores, so old search checkpoints are not resumed.
pub const ESTIMATOR_REVISION: u32 = 3;

/// Upper bound on partition moves tried by the I/O repair.
const MAX_PARTITION_MOVES: usize = 200_000;

/// Places analogue blocks on chips. Whole groups (a node with its synapses
/// and active dendrite, or the soma) are placed first-fit in order, then, if
/// any chip's I/O cells overflow, units are moved between chips (or onto a
/// new chip, up to `max_chips`) while that lowers, in order, the total I/O
/// overflow, the number of chips and the total I/O. A partition that fits
/// first-fit is returned unchanged. Returns (chip of each block, chips).
fn partition(
    circuit: &Circuit,
    usage: &[Usage],
    d: &DeviceModel,
    graph: &IoGraph,
    max_chips: u32,
) -> (Vec<u32>, usize) {
    let n = circuit.blocks.len();
    // Groups in deterministic order: soma first, then nodes by name.
    let mut groups: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for i in 0..n {
        if circuit.blocks[i].domain.is_analogue() {
            groups.entry(group_key(circuit, i)).or_default().push(i);
        }
    }
    let mut order: Vec<String> = groups.keys().cloned().collect();
    order.sort_by_key(|k| (k != "soma", k.clone()));
    // Placement units: a group that fits one chip, else its single blocks.
    let mut units: Vec<(Vec<usize>, Usage)> = Vec::new();
    for key in &order {
        let blocks = &groups[key];
        let mut gu = Usage::default();
        for &i in blocks {
            gu += usage[i];
        }
        if fits(&gu, d) {
            units.push((blocks.clone(), gu));
        } else {
            units.extend(blocks.iter().map(|&i| (vec![i], usage[i])));
        }
    }
    // First fit.
    let mut unit_chip = vec![0usize; units.len()];
    let mut chips: Vec<Usage> = vec![Usage::default()];
    for (u, (_, uu)) in units.iter().enumerate() {
        let cur = chips.len() - 1;
        let mut trial = chips[cur];
        trial += *uu;
        if fits(&trial, d) {
            chips[cur] = trial;
            unit_chip[u] = cur;
        } else {
            chips.push(*uu);
            unit_chip[u] = chips.len() - 1;
        }
    }
    let chip_of_units = |unit_chip: &[usize]| {
        let mut chip_of = vec![u32::MAX; n];
        for (u, (blocks, _)) in units.iter().enumerate() {
            for &i in blocks {
                chip_of[i] = unit_chip[u] as u32;
            }
        }
        chip_of
    };
    let nc_of = |unit_chip: &[usize]| unit_chip.iter().max().map_or(1, |&m| m + 1);
    let cost = |unit_chip: &[usize]| {
        let nc = nc_of(unit_chip);
        let io = graph.count(&chip_of_units(unit_chip), nc);
        let mut used = vec![false; nc];
        for &c in unit_chip {
            used[c] = true;
        }
        let overflow: u32 = io.iter().map(|&x| io_overflow(x, d)).sum();
        let total: u32 = io.iter().map(|x| x.0 + x.1).sum();
        ((overflow, used.iter().filter(|&&x| x).count(), total), io)
    };
    let (mut best, mut io) = cost(&unit_chip);
    let limit = nc_of(&unit_chip).max(units.len().min(max_chips as usize));
    let mut moves = 0usize;
    while best.0 > 0 && moves < MAX_PARTITION_MOVES {
        let mut improved = false;
        for u in 0..units.len() {
            let from = unit_chip[u];
            if io_overflow(io[from], d) == 0 {
                continue;
            }
            let nc = nc_of(&unit_chip);
            let mut load = vec![Usage::default(); nc];
            for (v, &c) in unit_chip.iter().enumerate() {
                if v != u {
                    load[c] += units[v].1;
                }
            }
            let mut pick: Option<(usize, _, _)> = None;
            for t in 0..=nc {
                if t == from || (t == nc && nc >= limit) {
                    continue;
                }
                let mut trial = load.get(t).copied().unwrap_or_default();
                trial += units[u].1;
                if !fits(&trial, d) {
                    continue;
                }
                unit_chip[u] = t;
                let (c, cio) = cost(&unit_chip);
                moves += 1;
                unit_chip[u] = from;
                if c < pick.as_ref().map_or(best, |p| p.1) {
                    pick = Some((t, c, cio));
                }
            }
            if let Some((t, c, cio)) = pick {
                unit_chip[u] = t;
                best = c;
                io = cio;
                improved = true;
            }
        }
        if !improved && best.0 > 0 {
            // No single move helps: try exchanging a unit on an overflowing
            // chip with a unit on another chip.
            let without = |unit_chip: &[usize], c: usize, out: usize| {
                let mut l = Usage::default();
                for (v, &cv) in unit_chip.iter().enumerate() {
                    if cv == c && v != out {
                        l += units[v].1;
                    }
                }
                l
            };
            'swap: for u in 0..units.len() {
                let a = unit_chip[u];
                if io_overflow(io[a], d) == 0 {
                    continue;
                }
                for v in 0..units.len() {
                    let b = unit_chip[v];
                    if b == a || moves >= MAX_PARTITION_MOVES {
                        continue;
                    }
                    let mut la = without(&unit_chip, a, u);
                    la += units[v].1;
                    let mut lb = without(&unit_chip, b, v);
                    lb += units[u].1;
                    if !fits(&la, d) || !fits(&lb, d) {
                        continue;
                    }
                    unit_chip[u] = b;
                    unit_chip[v] = a;
                    let (c, cio) = cost(&unit_chip);
                    moves += 1;
                    if c < best {
                        best = c;
                        io = cio;
                        improved = true;
                        break 'swap;
                    }
                    unit_chip[u] = a;
                    unit_chip[v] = b;
                }
            }
        }
        if !improved {
            break;
        }
    }
    // Drop chips a move emptied, keeping the order of the rest.
    let mut used = unit_chip.clone();
    used.sort_unstable();
    used.dedup();
    let unit_chip: Vec<usize> = unit_chip
        .iter()
        .map(|c| used.binary_search(c).expect("chip in use"))
        .collect();
    (chip_of_units(&unit_chip), used.len().max(1))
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
    let graph = IoGraph::new(circuit);
    let (chip_of, nc) = partition(circuit, &usage, d, &graph, max_chips);
    let mut chips: Vec<Usage> = vec![Usage::default(); nc];
    for i in 0..n {
        if chip_of[i] != u32::MAX {
            chips[chip_of[i] as usize] += usage[i];
        }
    }
    let io = graph.count(&chip_of, nc);
    let mut per_chip = Vec::new();
    let mut violations = Vec::new();
    let mut total = Usage::default();
    let mut power = 0.0;
    let mut deq = 0.0;
    for c in 0..nc {
        let mut u = chips[c];
        (u.analog_io, u.digital_io) = io[c];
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
    // Time-multiplexed datapath load: multiply-accumulates per hardware
    // second (one per input, one for the constant or leak, one more for a
    // product or table lookup) and state plus coefficient bits.
    let (mut macs_hw, mut state_bits) = (0.0, 0.0);
    for b in &circuit.blocks {
        if let Domain::Digital { period_ms, bits } = b.domain {
            digital_blocks += 1;
            updates += 1000.0 / period_ms;
            let inputs = b.inputs.len() as f64;
            let extra = f64::from(u8::from(matches!(
                b.prim,
                Primitive::Product | Primitive::Nonlinear { .. }
            )));
            macs_hw += (inputs + 1.0 + extra) * 1000.0 / period_ms / ts;
            state_bits += f64::from(bits) * (inputs + 2.0);
        }
    }
    total.digital_blocks = digital_blocks;
    let fpga_fraction_dedicated =
        f64::from(digital_blocks) * energy.fpga_luts_per_block / energy.fpga_lut_capacity;
    let fpga_fraction_time_multiplexed = if digital_blocks == 0 {
        0.0
    } else {
        (macs_hw / (energy.fpga_clock_hz * energy.fpga_mac_lanes))
            .max(energy.fpga_shared_datapath_luts / energy.fpga_lut_capacity)
            .max(state_bits / energy.fpga_ram_bits)
    };
    let fpga_fraction = match energy.fpga_architecture {
        FpgaArchitecture::Dedicated => fpga_fraction_dedicated,
        FpgaArchitecture::TimeMultiplexed => fpga_fraction_time_multiplexed,
    };
    if fpga_fraction > 1.0 {
        violations.push(format!(
            "digital blocks need {:.1} FPGAs of the assumed size ({:?})",
            fpga_fraction, energy.fpga_architecture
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
        fpga_fraction_dedicated,
        fpga_fraction_time_multiplexed,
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

    fn hybrid(presum: bool) -> Circuit {
        use crate::biological_reference::{CanonicalOptions, canonical};
        use crate::circuit_generator::{GeneratorOptions, Genome, generate};
        let r = canonical(&CanonicalOptions::default()).unwrap();
        let opts = GeneratorOptions {
            fpga_presum: presum,
            ..GeneratorOptions::default()
        };
        let dev = crate::fpaa_resource_model::An231e04::pika_measured();
        generate(&r, &Genome::hybrid(&r.spec), &opts, Some(dev.model()), "c").unwrap()
    }

    fn io_violations(est: &ResourceEstimate) -> Vec<String> {
        est.violations
            .iter()
            .filter(|v| v.contains("I/O"))
            .cloned()
            .collect()
    }

    #[test]
    fn io_repair_fits_the_hybrid_neuron_when_chips_are_free() {
        let dev = crate::fpaa_resource_model::An231e04::pika_measured();
        let e = EnergyModel::default();
        let c = hybrid(true);
        let est = estimate(&c, &dev, &e, u32::MAX);
        assert!(io_violations(&est).is_empty(), "{:?}", est.violations);
        // Every analogue block is placed exactly once.
        let placed: usize = est.per_chip.iter().map(|p| p.blocks.len()).sum();
        let analogue = c.blocks.iter().filter(|b| b.domain.is_analogue()).count();
        assert_eq!(placed, analogue);
        assert!(est.per_chip.iter().all(|p| !p.blocks.is_empty()));
        // A one-board budget cannot hold it; the repair stays within it.
        let board = estimate(&c, &dev, &e, 4);
        assert!(board.chips <= 4, "{} chips", board.chips);
        assert!(!io_violations(&board).is_empty());
    }

    #[test]
    fn io_repair_fits_the_all_analogue_neuron() {
        use crate::biological_reference::{CanonicalOptions, canonical};
        use crate::circuit_generator::{GeneratorOptions, Genome, generate};
        let r = canonical(&CanonicalOptions::default()).unwrap();
        let dev = crate::fpaa_resource_model::An231e04::pika_measured();
        let c = generate(
            &r,
            &Genome::all_analogue(&r.spec),
            &GeneratorOptions::default(),
            Some(dev.model()),
            "b",
        )
        .unwrap();
        let est = estimate(&c, &dev, &EnergyModel::default(), u32::MAX);
        // Swaps clear the overflow single moves leave on the soma chip.
        assert!(io_violations(&est).is_empty(), "{:?}", est.violations);
        assert!(est.feasible, "{:?}", est.violations);
    }

    #[test]
    fn fpga_presum_saves_dac_channels() {
        let dev = crate::fpaa_resource_model::An231e04::pika_measured();
        let e = EnergyModel::default();
        let (with, without) = (hybrid(true), hybrid(false));
        let io = |c: &Circuit| {
            estimate(c, &dev, &e, u32::MAX)
                .per_chip
                .iter()
                .map(|p| p.usage.analog_io)
                .sum::<u32>()
        };
        assert!(
            io(&with) < io(&without),
            "{} vs {}",
            io(&with),
            io(&without)
        );
        // No analogue block reads more than one FPGA signal after the sum.
        for b in with.blocks.iter().filter(|b| b.domain.is_analogue()) {
            let fpga = b
                .inputs
                .iter()
                .filter(|t| !with.blocks[t.from].domain.is_analogue())
                .count();
            assert!(fpga <= 1, "{} reads {fpga} FPGA signals", b.id);
        }
    }

    #[test]
    fn fpga_architectures_are_both_reported() {
        let dev = crate::fpaa_resource_model::An231e04::pika_measured();
        let c = hybrid(true);
        let shared = estimate(&c, &dev, &EnergyModel::default(), u32::MAX);
        let dedicated = estimate(
            &c,
            &dev,
            &EnergyModel {
                fpga_architecture: FpgaArchitecture::Dedicated,
                ..EnergyModel::default()
            },
            u32::MAX,
        );
        assert_eq!(shared.fpga_fraction, shared.fpga_fraction_time_multiplexed);
        assert_eq!(dedicated.fpga_fraction, dedicated.fpga_fraction_dedicated);
        assert_eq!(
            shared.fpga_fraction_dedicated,
            dedicated.fpga_fraction_dedicated
        );
        // About 200 digital blocks: several dedicated-datapath FPGAs, but
        // one time-multiplexed FPGA.
        assert!(dedicated.fpga_fraction > 1.0);
        assert!(shared.fpga_fraction < 1.0);
    }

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
