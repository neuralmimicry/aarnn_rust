// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Circuit generator (AMES module `circuit-generator`).
//!
//! Turns a biological reference plus a [`Genome`] (design choices `h` and
//! circuit parameters `theta` of the spec's objective) into a vendor-neutral
//! [`Circuit`]. The genome decides, per biological component:
//!
//! - compartment lumping per branch (`comps_per_branch`) and Rall-style
//!   sharing of one equivalent circuit by same-class branches;
//! - synapse representation (separate AMPA/NMDA/GABA traces, merged
//!   excitatory trace, or one signed trace), NMDA gate realisation (LUT
//!   sigmoid, linearised gate, or ungated at rest);
//! - analogue / digital / omitted placement of the active dendrite, the
//!   adaptive threshold and the synaptic traces (the hardware/software
//!   partition);
//! - soma realisation (Izhikevich with a multiplier or LUT square, or an
//!   adaptive LIF with a comparator threshold);
//! - time scale (real time or accelerated), membrane voltage mapping and
//!   multiplicative corrections of time constants and gains.
//!
//! Lumping k compartments in series multiplies capacitance by k (currents
//! divide by k) and sets the axial conductance between node centres to
//! g_c / ((k_a + k_b)/2). Sharing N parallel branches is Rall's equivalent
//! cylinder: currents divide by N and the soma receives N x the trunk
//! current. Whether either survives is decided by the fidelity evaluator,
//! not assumed.

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

use crate::biological_reference::{BiologicalReference, NeuronSpec, Sign, Target};
use crate::circuit_ir::{
    BioRole, Block, CIRCUIT_SCHEMA, Circuit, Constraint, CurrentPort, DigitalInterface, Domain,
    EventPath, EventPort, NonlinearFn, NonlinearImpl, Primitive, Probes, Receptor, Reset,
    ResetMode, ResetOn, SignalScale, Term,
};
use crate::electrophysiology_model::nmda_gate;
use crate::error::{AmesError, Result};
use crate::fpaa_resource_model::{DeviceModel, plan_clocks};
use crate::morphology_extractor::DendriteClass;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum SomaMode {
    IzhMultiplier,
    IzhLut,
    AdaptiveLif,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum SynapseMode {
    Separate,
    MergedExcitatory,
    Bipolar,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum GateMode {
    Lut,
    Linearised,
    Ungated,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum Placement {
    Analogue,
    Digital,
    Omit,
}

/// Design choices and parameters of one candidate implementation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Genome {
    pub comps_per_branch: Vec<u8>,
    pub share_branches: bool,
    pub synapse_mode: SynapseMode,
    pub nmda_gate: GateMode,
    pub active_dendrite: Placement,
    pub adaptive_threshold: Placement,
    /// Synaptic traces: analogue or digital (FPGA). `Omit` is not allowed.
    pub traces: Placement,
    pub soma: SomaMode,
    /// log10(hardware s per biological s), in [-3, 0].
    pub log10_time_scale: f64,
    pub membrane_mv_per_volt: f64,
    pub tau_corr: f64,
    pub coupling_corr: f64,
    pub syn_gain_corr: f64,
    pub lif_threshold_mv: f64,
    /// Events scheduled by an FPGA (true) or by the host (false).
    pub event_path_fpga: bool,
    /// Realise the synaptic driving force (E - V) with multipliers (true)
    /// or approximate synapses as current sources (false).
    pub driving_force: bool,
    /// Enable the op-amps' auto-null (DS21: 250 uV typical offset instead
    /// of 3 mV; ~60 ms settle after a reconfiguration, AN302).
    pub autonull: bool,
    /// Membrane voltage at 0 V circuit (mV); with `membrane_mv_per_volt`
    /// this places the membrane range on the SAR/LUT input range.
    pub membrane_offset_mv: f64,
    /// Multiplier on synaptic trace/current signal ranges (headroom vs
    /// resolution).
    pub signal_headroom: f64,
    /// log2 of the clock oversampling: each analogue integrator's clock is
    /// at least 2^x times its fastest coefficient rate (smaller per-clock
    /// steps, less discretisation error) as long as its slowest
    /// coefficient stays inside the capacitor-ratio range.
    pub log2_oversampling: f64,
}

impl Genome {
    /// Variant (b): everything analogue on the FPAA, full compartments,
    /// separate receptors, LUT NMDA gate, real time.
    pub fn all_analogue(spec: &NeuronSpec) -> Self {
        Self {
            comps_per_branch: branch_sizes(spec),
            share_branches: false,
            synapse_mode: SynapseMode::Separate,
            nmda_gate: GateMode::Lut,
            active_dendrite: Placement::Analogue,
            adaptive_threshold: Placement::Analogue,
            traces: Placement::Analogue,
            soma: SomaMode::IzhMultiplier,
            log10_time_scale: 0.0,
            membrane_mv_per_volt: 50.0,
            tau_corr: 1.0,
            coupling_corr: 1.0,
            syn_gain_corr: 1.0,
            lif_threshold_mv: -52.0,
            event_path_fpga: false,
            driving_force: true,
            autonull: true,
            membrane_offset_mv: -30.0,
            signal_headroom: 1.0,
            log2_oversampling: 1.0,
        }
    }

    /// Variant (c): FPAA membranes and soma; synaptic traces, NMDA gating,
    /// active dendrite and threshold adaptation on an FPGA.
    pub fn hybrid(spec: &NeuronSpec) -> Self {
        Self {
            traces: Placement::Digital,
            active_dendrite: Placement::Digital,
            adaptive_threshold: Placement::Digital,
            nmda_gate: GateMode::Lut,
            event_path_fpga: true,
            ..Self::all_analogue(spec)
        }
    }

    /// Ideal continuous-time version of the full structure (generator and
    /// simulator self-check: must reproduce the reference).
    pub fn ideal(spec: &NeuronSpec) -> Self {
        Self::all_analogue(spec)
    }

    pub fn time_scale(&self) -> f64 {
        10f64.powf(self.log10_time_scale.clamp(-3.0, 0.0))
    }

    pub fn validate(&self, spec: &NeuronSpec) -> Result<()> {
        let sizes = branch_sizes(spec);
        if self.comps_per_branch.len() != sizes.len() {
            return Err(AmesError::invalid(format!(
                "genome has {} branch entries, reference has {} branches",
                self.comps_per_branch.len(),
                sizes.len()
            )));
        }
        for (g, s) in self.comps_per_branch.iter().zip(&sizes) {
            if *g == 0 || g > s {
                return Err(AmesError::invalid(format!(
                    "branch keeps {g} of {s} compartments"
                )));
            }
        }
        if self.traces == Placement::Omit {
            return Err(AmesError::invalid("synaptic traces cannot be omitted"));
        }
        for (n, v, lo, hi) in [
            ("log10_time_scale", self.log10_time_scale, -3.0, 0.0),
            (
                "membrane_mv_per_volt",
                self.membrane_mv_per_volt,
                10.0,
                120.0,
            ),
            ("tau_corr", self.tau_corr, 0.25, 4.0),
            ("coupling_corr", self.coupling_corr, 0.25, 4.0),
            ("syn_gain_corr", self.syn_gain_corr, 0.25, 4.0),
            ("lif_threshold_mv", self.lif_threshold_mv, -70.0, -30.0),
            ("membrane_offset_mv", self.membrane_offset_mv, -80.0, 0.0),
            ("signal_headroom", self.signal_headroom, 0.25, 8.0),
            ("log2_oversampling", self.log2_oversampling, 0.0, 5.0),
        ] {
            if !(v.is_finite() && v >= lo && v <= hi) {
                return Err(AmesError::invalid(format!(
                    "genome {n} = {v} outside [{lo}, {hi}]"
                )));
            }
        }
        Ok(())
    }
}

/// Compartments per branch, in `branch_ids` order.
pub fn branch_sizes(spec: &NeuronSpec) -> Vec<u8> {
    spec.branch_ids()
        .iter()
        .map(|&b| spec.branch_compartments(b).len().min(255) as u8)
        .collect()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GeneratorOptions {
    /// Host event timing resolution (Raspberry Pi GPIO pulses). ASSUMED.
    pub host_resolution_hw_s: f64,
    /// FPGA event timing resolution. ASSUMED (100 MHz fabric clock).
    pub fpga_resolution_hw_s: f64,
    /// FPGA state update period in hardware seconds. ASSUMED.
    pub fpga_period_hw_s: f64,
    pub fpga_bits: u8,
    /// Event amplitude resolution (pulse width or DAC code). ASSUMED.
    pub event_amplitude_bits: u8,
    /// Sum the FPGA inputs of each analogue block in the FPGA so they cross
    /// as one DAC channel (one I/O cell) instead of one per source.
    #[serde(default = "default_true")]
    pub fpga_presum: bool,
}

fn default_true() -> bool {
    true
}

impl Default for GeneratorOptions {
    fn default() -> Self {
        Self {
            host_resolution_hw_s: 10.0e-6,
            fpga_resolution_hw_s: 10.0e-9,
            fpga_period_hw_s: 20.0e-6,
            fpga_bits: 24,
            event_amplitude_bits: 8,
            fpga_presum: true,
        }
    }
}

/// One circuit node standing for one or more reference compartments.
#[derive(Debug, Clone)]
struct Node {
    refs: Vec<usize>,
    /// Compartments lumped in series.
    k: f64,
    /// Parallel branches sharing this node (equivalent cylinder).
    mult: f64,
    parent: Option<usize>,
    g_c: f64,
    tau_m: f64,
    fwd: f64,
    bap: f64,
    branching_gain: f64,
    name: String,
}

fn build_nodes(spec: &NeuronSpec, g: &Genome) -> Vec<Node> {
    let branches = spec.branch_ids();
    // Chunk each branch.
    let mut per_branch: Vec<(DendriteClass, Vec<Vec<usize>>)> = Vec::new();
    for (bi, &b) in branches.iter().enumerate() {
        let comps = spec.branch_compartments(b);
        let m = usize::from(g.comps_per_branch[bi]).clamp(1, comps.len());
        let base = comps.len() / m;
        let extra = comps.len() % m;
        let mut chunks = Vec::new();
        let mut at = 0;
        for c in 0..m {
            let sz = base + usize::from(c < extra);
            chunks.push(comps[at..at + sz].to_vec());
            at += sz;
        }
        per_branch.push((spec.compartments[comps[0]].class, chunks));
    }
    // Group branches that share one equivalent circuit.
    let mut groups: Vec<Vec<usize>> = Vec::new();
    for bi in 0..per_branch.len() {
        let key = (per_branch[bi].0, per_branch[bi].1.len());
        match groups
            .iter_mut()
            .find(|gr| g.share_branches && (per_branch[gr[0]].0, per_branch[gr[0]].1.len()) == key)
        {
            Some(gr) => gr.push(bi),
            None => groups.push(vec![bi]),
        }
    }
    let mut nodes: Vec<Node> = Vec::new();
    for gr in &groups {
        let lead = &per_branch[gr[0]].1;
        let mult = gr.len() as f64;
        let mut parent: Option<usize> = None;
        for (ci, chunk) in lead.iter().enumerate() {
            let first = &spec.compartments[chunk[0]];
            let mut refs = Vec::new();
            for &bi in gr {
                refs.extend(per_branch[bi].1[ci].iter().copied());
            }
            let idx = nodes.len();
            nodes.push(Node {
                refs,
                k: chunk.len() as f64,
                mult,
                parent,
                g_c: first.coupling_per_ms * g.coupling_corr,
                tau_m: first.tau_m_ms * g.tau_corr,
                fwd: spec.compartments[lead[0][0]].forward_gain,
                bap: spec.compartments[lead[0][0]].bap_gain,
                branching_gain: first.branching_gain,
                name: format!("n{}_{}", gr[0], ci),
            });
            parent = Some(idx);
        }
    }
    nodes
}

/// A named input and its gain.
type Input = (String, f64);

struct Builder {
    blocks: Vec<Block>,
    names: HashMap<String, usize>,
    pending: Vec<Vec<(String, f64)>>,
    reset_names: Vec<[Option<(String, ResetOn, ResetMode)>; 2]>,
}

impl Builder {
    #[allow(clippy::too_many_arguments)]
    fn add(
        &mut self,
        id: String,
        role: BioRole,
        domain: Domain,
        prim: Primitive,
        constant: f64,
        scale: SignalScale,
        inputs: Vec<(String, f64)>,
    ) -> usize {
        let i = self.blocks.len();
        self.names.insert(id.clone(), i);
        self.blocks.push(Block {
            id,
            role,
            domain,
            prim,
            inputs: Vec::new(),
            constant,
            scale,
        });
        self.pending.push(inputs);
        self.reset_names.push([None, None]);
        i
    }

    fn idx(&self, name: &str) -> Result<usize> {
        self.names
            .get(name)
            .copied()
            .ok_or_else(|| AmesError::invalid(format!("generator: unknown block {name}")))
    }

    /// Sums the FPGA (digital) inputs of each analogue block in the FPGA,
    /// so they cross into the FPAA as one DAC channel instead of one channel
    /// per source. The weights move into the FPGA's fixed point and the
    /// analogue block keeps one unit-gain input. Each DAC channel costs an
    /// I/O cell, which is the AN231E04's binding resource. The new block's
    /// scale covers the full range of every summed input.
    fn presum_digital_inputs(&mut self) {
        for i in 0..self.blocks.len() {
            if !self.blocks[i].domain.is_analogue() {
                continue;
            }
            let digital_src = |name: &str| {
                self.names
                    .get(name)
                    .copied()
                    .filter(|&j| !self.blocks[j].domain.is_analogue())
            };
            let (dig, keep): (Vec<Input>, Vec<Input>) = self.pending[i]
                .iter()
                .filter(|(_, g)| *g != 0.0)
                .cloned()
                .partition(|(n, _)| digital_src(n).is_some());
            if dig.len() < 2 {
                continue;
            }
            let first = digital_src(&dig[0].0).expect("partitioned as digital");
            let domain = self.blocks[first].domain;
            let (mut upv, mut offset) = (0.0, 0.0);
            for (n, g) in &dig {
                let s = self.blocks[self.names[n]].scale;
                upv += g.abs() * s.units_per_volt;
                offset += g * s.offset;
            }
            let site = match &self.blocks[i].role {
                BioRole::DendriticMembrane { compartments } => compartments
                    .first()
                    .map(|&c| Target::Compartment(c))
                    .unwrap_or(Target::Soma),
                _ => Target::Soma,
            };
            let name = format!("fpga_sum_{}", self.blocks[i].id);
            self.add(
                name.clone(),
                BioRole::SynapticCurrent { site },
                domain,
                Primitive::Sum,
                0.0,
                sc(upv.max(f64::MIN_POSITIVE), offset),
                dig,
            );
            let mut ins = keep;
            ins.push((name, 1.0));
            self.pending[i] = ins;
        }
    }

    fn finish(mut self) -> Result<(Vec<Block>, HashMap<String, usize>)> {
        for i in 0..self.blocks.len() {
            let mut terms = Vec::new();
            for (name, gain) in std::mem::take(&mut self.pending[i]) {
                if gain != 0.0 {
                    terms.push(Term {
                        from: self.idx(&name)?,
                        gain,
                    });
                }
            }
            self.blocks[i].inputs = terms;
            let rn = self.reset_names[i].clone();
            if let Primitive::Integrator { reset, reset2, .. } = &mut self.blocks[i].prim {
                let mk = |r: &Option<(String, ResetOn, ResetMode)>| -> Result<Option<Reset>> {
                    match r {
                        None => Ok(None),
                        Some((n, on, mode)) => Ok(Some(Reset {
                            trigger: self.names.get(n).copied().ok_or_else(|| {
                                AmesError::invalid(format!("generator: unknown trigger {n}"))
                            })?,
                            on: *on,
                            mode: *mode,
                        })),
                    }
                };
                *reset = mk(&rn[0])?;
                *reset2 = mk(&rn[1])?;
            }
        }
        Ok((self.blocks, self.names))
    }
}

fn integ(leak: f64, rest: f64, init: f64, lo: f64, hi: f64) -> Primitive {
    Primitive::Integrator {
        leak_per_ms: leak.max(0.0),
        rest,
        init,
        lo,
        hi,
        reset: None,
        reset2: None,
    }
}

fn sc(units_per_volt: f64, offset: f64) -> SignalScale {
    SignalScale {
        units_per_volt: units_per_volt.max(1e-6),
        offset,
    }
}

/// Generate the circuit for `reference` under genome `g`. `device` is used
/// for clock planning of analogue blocks (None: continuous-time fabric, no
/// clocks).
pub fn generate(
    reference: &BiologicalReference,
    g: &Genome,
    opts: &GeneratorOptions,
    device: Option<&DeviceModel>,
    variant: &str,
) -> Result<Circuit> {
    let spec = &reference.spec;
    spec.validate()?;
    g.validate(spec)?;
    let ts = g.time_scale();
    let rest = spec.rest_mv;
    let kin = &spec.kinetics;
    let gsyn = kin.synaptic_gain * kin.excitability_gain * g.syn_gain_corr;
    let nodes = build_nodes(spec, g);
    let mut ref_to_node = vec![usize::MAX; spec.compartments.len()];
    for (ni, n) in nodes.iter().enumerate() {
        for &r in &n.refs {
            ref_to_node[r] = ni;
        }
    }
    let an = Domain::Analogue { clock: 0 };
    let fpga_period_ms = opts.fpga_period_hw_s / ts * 1000.0;
    let dig = Domain::Digital {
        period_ms: fpga_period_ms.max(1e-4),
        bits: opts.fpga_bits,
    };
    let dom = |p: Placement| if p == Placement::Digital { dig } else { an };
    let trace_dom = dom(g.traces);
    let mem = sc(g.membrane_mv_per_volt, g.membrane_offset_mv);
    let max_w = spec
        .synapses
        .iter()
        .map(|s| s.weight * s.attenuation)
        .fold(0.0, f64::max)
        .max(1e-3);
    // Signal ranges grow with the square root of the synapses summed on a
    // trace (Poisson input) and with the genome's headroom factor.
    let trace_scale = |n: f64| {
        sc(
            3.0 * max_w * n.max(1.0).sqrt() * g.signal_headroom / 2.0,
            0.0,
        )
    };
    let cur_sc = sc((6.0 * max_w * gsyn * g.signal_headroom).max(1.0) / 2.0, 0.0);
    let mut b = Builder {
        blocks: Vec::new(),
        names: HashMap::new(),
        pending: Vec::new(),
        reset_names: Vec::new(),
    };
    let node_name = |ni: usize| format!("V_{}", nodes[ni].name);
    let site_of_node = |ni: usize| Target::Compartment(nodes[ni].refs[0]);

    // Sites: soma plus every node; which receptors appear per site.
    let site_name = |site: Option<usize>| match site {
        None => "soma".to_string(),
        Some(ni) => nodes[ni].name.clone(),
    };
    let mut receptors: BTreeMap<(Option<usize>, Receptor), f64> = BTreeMap::new();
    let gate_rest = nmda_gate(kin.nmda_voltage_sensitivity, rest);
    let r = kin.nmda_ratio;
    let tau_e_eff = ((1.0 - r) * kin.ampa_tau_ms + r * gate_rest * kin.nmda_tau_ms)
        / ((1.0 - r) + r * gate_rest).max(1e-9);
    let tau_of = |rc: Receptor| match rc {
        Receptor::Ampa => kin.ampa_tau_ms,
        Receptor::Nmda => kin.nmda_tau_ms,
        Receptor::Gaba => kin.gaba_tau_ms,
        Receptor::Excitatory | Receptor::Bipolar => tau_e_eff,
    } * g.tau_corr;
    struct Ev {
        syn: usize,
        site: Option<usize>,
        rc: Receptor,
        jump: f64,
        gated: bool,
    }
    let mut evs: Vec<Ev> = Vec::new();
    for (si, s) in spec.synapses.iter().enumerate() {
        let site = match s.target {
            Target::Soma => None,
            Target::Compartment(c) => Some(ref_to_node[c]),
        };
        let amount = s.weight * s.attenuation;
        let mut push = |rc: Receptor, jump: f64, gated: bool| {
            *receptors.entry((site, rc)).or_insert(0.0) += 1.0;
            evs.push(Ev {
                syn: si,
                site,
                rc,
                jump,
                gated,
            });
        };
        match (s.sign, g.synapse_mode) {
            (Sign::Excitatory, SynapseMode::Separate) => {
                if 1.0 - r > 0.0 {
                    push(Receptor::Ampa, amount * (1.0 - r), false);
                }
                if r > 0.0 {
                    let gated = g.nmda_gate != GateMode::Ungated;
                    push(
                        Receptor::Nmda,
                        amount * r * if gated { 1.0 } else { gate_rest },
                        gated,
                    );
                }
            }
            (Sign::Excitatory, SynapseMode::MergedExcitatory | SynapseMode::Bipolar) => {
                let rc = if g.synapse_mode == SynapseMode::Bipolar {
                    Receptor::Bipolar
                } else {
                    Receptor::Excitatory
                };
                // Charge-preserving at rest: one trace with tau_e_eff.
                push(rc, amount * ((1.0 - r) + r * gate_rest), false);
            }
            (Sign::Inhibitory, SynapseMode::Bipolar) => {
                push(
                    Receptor::Bipolar,
                    -amount * kin.gaba_tau_ms / tau_e_eff.max(1e-9),
                    false,
                );
            }
            (Sign::Inhibitory, _) => push(Receptor::Gaba, amount, false),
        }
    }
    let gate_needed: Vec<Option<usize>> = {
        let mut v: Vec<Option<usize>> = evs.iter().filter(|e| e.gated).map(|e| e.site).collect();
        v.sort();
        v.dedup();
        v
    };
    let site_v = |site: Option<usize>| match site {
        None => "v".to_string(),
        Some(ni) => node_name(ni),
    };
    // Mass factor per site (currents divide by lumped capacitance).
    let site_mass = |site: Option<usize>| match site {
        None => 1.0,
        Some(ni) => nodes[ni].k * nodes[ni].mult,
    };

    // ---- combinational: NMDA gates ----
    let gate_sc = sc(0.5, 0.0);
    for &site in &gate_needed {
        let name = format!("gate_{}", site_name(site));
        let s = kin.nmda_voltage_sensitivity;
        let gdom = if g.traces == Placement::Digital {
            dig
        } else {
            an
        };
        let role = BioRole::NmdaGate {
            site: site.map(site_of_node).unwrap_or(Target::Soma),
        };
        match g.nmda_gate {
            GateMode::Lut | GateMode::Ungated => {
                let implementation = if gdom.is_analogue() {
                    NonlinearImpl::Lut
                } else {
                    NonlinearImpl::Ideal
                };
                b.add(
                    name,
                    role,
                    gdom,
                    Primitive::Nonlinear {
                        f: NonlinearFn::Sigmoid {
                            slope: s,
                            x_half: -40.0,
                        },
                        implementation,
                    },
                    0.0,
                    gate_sc,
                    vec![(site_v(site), 1.0)],
                );
            }
            GateMode::Linearised => {
                // Tangent of the sigmoid at rest, clamped to [0, 1].
                let g1 = s * gate_rest * (1.0 - gate_rest);
                b.add(
                    name,
                    role,
                    gdom,
                    Primitive::Nonlinear {
                        f: NonlinearFn::Clamp { lo: 0.0, hi: 1.0 },
                        implementation: if gdom.is_analogue() {
                            NonlinearImpl::PiecewiseLinear
                        } else {
                            NonlinearImpl::Ideal
                        },
                    },
                    gate_rest - g1 * rest,
                    gate_sc,
                    vec![(site_v(site), g1)],
                );
            }
        }
    }

    // ---- synaptic current per site (+ active dendrite) ----
    // Name of the signal(s) feeding each site's membrane: (name, gain).
    let mut site_inputs: BTreeMap<Option<usize>, Vec<(String, f64)>> = BTreeMap::new();
    let sites: Vec<Option<usize>> = {
        let mut v: Vec<Option<usize>> = receptors.keys().map(|k| k.0).collect();
        v.dedup();
        v
    };
    let trace_name = |site: Option<usize>, rc: Receptor| format!("tr_{}_{:?}", site_name(site), rc);
    let sign_of = |rc: Receptor| if rc == Receptor::Gaba { -1.0 } else { 1.0 };
    let ad_on = spec.dendrite.enabled && g.active_dendrite != Placement::Omit;
    for &site in &sites {
        let rcs: Vec<Receptor> = receptors
            .keys()
            .filter(|k| k.0 == site)
            .map(|k| k.1)
            .collect();
        let df_dom = if g.traces == Placement::Digital {
            dig
        } else {
            an
        };
        let df_on = g.driving_force && kin.conductance_based;
        let exc: Vec<(String, f64)> = rcs
            .iter()
            .filter(|&&rc| rc != Receptor::Gaba && rc != Receptor::Bipolar)
            .map(|&rc| (trace_name(site, rc), gsyn))
            .collect();
        let inh: Vec<(String, f64)> = rcs
            .iter()
            .filter(|&&rc| rc == Receptor::Gaba)
            .map(|&rc| (trace_name(site, rc), gsyn))
            .collect();
        let raw: Vec<(String, f64)> = if df_on {
            let sn = site_name(site);
            let srole = || BioRole::SynapticCurrent {
                site: site.map(site_of_node).unwrap_or(Target::Soma),
            };
            let mut v = Vec::new();
            // Driving force normalised to 1 at rest:
            // exc (E_e - V)/(E_e - E_L), inh (V - E_i)/(E_L - E_i).
            let (ee, ei) = (kin.reversal_exc_mv, kin.reversal_inh_mv);
            for (tag, list, c0, c1, sign) in [
                ("E", &exc, ee / (ee - rest), -1.0 / (ee - rest), 1.0),
                ("I", &inh, -ei / (rest - ei), 1.0 / (rest - ei), -1.0),
            ] {
                if list.is_empty() {
                    continue;
                }
                b.add(
                    format!("g{tag}_{sn}"),
                    srole(),
                    df_dom,
                    Primitive::Sum,
                    0.0,
                    cur_sc,
                    list.clone(),
                );
                b.add(
                    format!("df{tag}_{sn}"),
                    srole(),
                    df_dom,
                    Primitive::Sum,
                    c0,
                    sc(1.0, 1.0),
                    vec![(site_v(site), c1)],
                );
                b.add(
                    format!("i{tag}_{sn}"),
                    srole(),
                    df_dom,
                    Primitive::Product,
                    0.0,
                    cur_sc,
                    vec![
                        (format!("g{tag}_{sn}"), 1.0),
                        (format!("df{tag}_{sn}"), 1.0),
                    ],
                );
                v.push((format!("i{tag}_{sn}"), sign));
            }
            v.extend(
                rcs.iter()
                    .filter(|&&rc| rc == Receptor::Bipolar)
                    .map(|&rc| (trace_name(site, rc), gsyn)),
            );
            v
        } else {
            rcs.iter()
                .map(|&rc| (trace_name(site, rc), sign_of(rc) * gsyn))
                .collect()
        };
        let mass = site_mass(site);
        let needs_sum = g.traces == Placement::Digital || (ad_on && site.is_some());
        if !needs_sum {
            site_inputs.insert(
                site,
                raw.into_iter().map(|(n, gn)| (n, gn / mass)).collect(),
            );
            continue;
        }
        let sum_dom = if g.traces == Placement::Digital {
            dig
        } else {
            an
        };
        let role = BioRole::SynapticCurrent {
            site: site.map(site_of_node).unwrap_or(Target::Soma),
        };
        let isum = format!("I_{}", site_name(site));
        b.add(
            isum.clone(),
            role,
            sum_dom,
            Primitive::Sum,
            0.0,
            cur_sc,
            raw,
        );
        let mut feeds = vec![(isum.clone(), 1.0 / mass)];
        if let (true, Some(ni)) = (ad_on, site) {
            let ad = &spec.dendrite;
            let ad_dom = dom(g.active_dendrite);
            let pwl = if ad_dom.is_analogue() {
                NonlinearImpl::PiecewiseLinear
            } else {
                NonlinearImpl::Ideal
            };
            let lut = if ad_dom.is_analogue() {
                NonlinearImpl::Lut
            } else {
                NonlinearImpl::Ideal
            };
            let sn = site_name(site);
            let role = |part: &str| BioRole::ActiveDendrite {
                site: site_of_node(ni),
                part: part.into(),
            };
            let bf = nodes[ni].branching_gain.clamp(1.0, 3.0);
            b.add(
                format!("ADrect_{sn}"),
                role("rectify"),
                ad_dom,
                Primitive::Nonlinear {
                    f: NonlinearFn::Rectify,
                    implementation: pwl,
                },
                0.0,
                cur_sc,
                vec![(isum.clone(), 1.0)],
            );
            b.add(
                format!("ADtrig_{sn}"),
                role("plateau-trigger"),
                ad_dom,
                Primitive::Nonlinear {
                    f: NonlinearFn::Saturating {
                        threshold: ad.plateau_threshold,
                    },
                    implementation: lut,
                },
                0.0,
                sc(0.5, 0.0),
                vec![(format!("ADca_{sn}"), 1.0)],
            );
            b.add(
                format!("ADgain_{sn}"),
                role("gain-minus-one"),
                ad_dom,
                Primitive::Nonlinear {
                    f: NonlinearFn::Clamp { lo: 0.0, hi: 2.0 },
                    implementation: pwl,
                },
                0.0,
                sc(1.0, 0.0),
                vec![(format!("ADpl_{sn}"), ad.plateau_gain * bf)],
            );
            b.add(
                format!("ADmix_{sn}"),
                role("mix"),
                ad_dom,
                Primitive::Sum,
                0.0,
                cur_sc,
                vec![(format!("ADrect_{sn}"), 0.75), (isum.clone(), 0.25)],
            );
            b.add(
                format!("ADprod_{sn}"),
                role("gain-product"),
                ad_dom,
                Primitive::Product,
                0.0,
                cur_sc,
                // The multiplier's SAR digitises its second operand. The
                // gain is bounded in [0, 2] on 1 unit/V, so it loses far
                // less to 8 bits than the mixed current does.
                vec![(format!("ADmix_{sn}"), 1.0), (format!("ADgain_{sn}"), 1.0)],
            );
            // Calcium: dca/dt = influx * 0.75 * rect(I) - ca / tau. The
            // engine drives it with the summed current; for a lumped node
            // the per-compartment current is I / mass.
            b.add(
                format!("ADca_{sn}"),
                role("calcium"),
                ad_dom,
                integ(1.0 / (ad.ca_tau_ms * g.tau_corr), 0.0, 0.0, 0.0, 1.0e6),
                0.0,
                sc(50.0, 0.0),
                vec![(format!("ADrect_{sn}"), ad.ca_influx_gain * 0.75 / mass)],
            );
            let ltau = 1.0 / (ad.plateau_tau_ms * g.tau_corr);
            b.add(
                format!("ADpl_{sn}"),
                role("plateau"),
                ad_dom,
                integ(ltau, 0.0, 0.0, 0.0, 1.0),
                0.0,
                sc(0.5, 0.0),
                vec![(format!("ADtrig_{sn}"), ltau)],
            );
            feeds.push((format!("ADprod_{sn}"), 1.0 / mass));
        }
        site_inputs.insert(site, feeds);
    }

    // ---- soma nonlinearity (combinational) ----
    let soma = &spec.soma;
    let izh = matches!(g.soma, SomaMode::IzhMultiplier | SomaMode::IzhLut);
    if izh {
        b.add(
            "sqv".into(),
            BioRole::SomaNonlinearity,
            an,
            Primitive::Nonlinear {
                f: NonlinearFn::Square,
                implementation: if g.soma == SomaMode::IzhLut {
                    NonlinearImpl::Lut
                } else {
                    NonlinearImpl::Multiplier
                },
            },
            0.0,
            sc(8100.0 / 2.5, 0.0),
            vec![("v".into(), 1.0)],
        );
    }

    // ---- comparator (axon hillock) ----
    let mut threshold = if izh {
        soma.v_peak_mv
    } else {
        g.lif_threshold_mv
    };
    let mut threshold_note = None;
    if let Some(dev) = device {
        // The spike detector must sit inside the analogue range; the
        // Izhikevich upstroke above about -40 mV is explosive, so a lower
        // detection level moves spike times by well under a millisecond.
        let top = mem.offset + 0.9 * dev.rail_v * mem.units_per_volt;
        if threshold > top {
            threshold_note = Some(format!(
                "spike detection lowered from {threshold:.1} mV to {top:.1} mV to stay inside the rails"
            ));
            threshold = top;
        }
    }
    b.add(
        "hillock".into(),
        BioRole::AxonHillock,
        an,
        Primitive::Comparator {
            threshold,
            hysteresis: 0.0,
            refractory_ms: soma.refractory_ms,
        },
        0.0,
        mem,
        vec![("v".into(), 1.0)],
    );

    // ---- dendritic membranes ----
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); nodes.len()];
    for (i, n) in nodes.iter().enumerate() {
        if let Some(p) = n.parent {
            children[p].push(i);
        }
    }
    let g_axial = |a: &Node, kb: f64| a.g_c / ((a.k + kb) / 2.0);
    let mut soma_couplings: Vec<(String, f64)> = Vec::new();
    for (ni, n) in nodes.iter().enumerate() {
        let gl = 1.0 / n.tau_m;
        let mut leak = gl;
        let mut ins: Vec<(String, f64)> = Vec::new();
        match n.parent {
            None => {
                let gs = g_axial(n, 1.0);
                let up = gs * n.bap / n.k;
                leak += up;
                ins.push(("v".into(), up));
                soma_couplings.push((node_name(ni), n.fwd * gs * n.mult));
            }
            Some(p) => {
                let ga = g_axial(n, nodes[p].k) / n.k;
                leak += ga;
                ins.push((node_name(p), ga));
            }
        }
        for &c in &children[ni] {
            let ga = g_axial(&nodes[c], n.k) / n.k;
            leak += ga;
            ins.push((node_name(c), ga));
        }
        if let Some(extra) = site_inputs.get(&Some(ni)) {
            ins.extend(extra.iter().cloned());
        }
        b.add(
            node_name(ni),
            BioRole::DendriticMembrane {
                compartments: n.refs.clone(),
            },
            an,
            integ(leak, gl * rest / leak, rest, -120.0, 60.0),
            0.0,
            mem,
            ins,
        );
    }

    // ---- soma integrators ----
    let g_load: f64 = soma_couplings.iter().map(|x| x.1).sum();
    let at = &soma.adaptive_threshold;
    let theta_on = at.enabled && g.adaptive_threshold != Placement::Omit;
    let mut v_in: Vec<(String, f64)> = soma_couplings.clone();
    v_in.push(("u".into(), -1.0));
    if theta_on {
        v_in.push(("theta".into(), -1.0));
    }
    if let Some(extra) = site_inputs.get(&None) {
        v_in.extend(extra.iter().cloned());
    }
    let (v_leak, v_rest, v_const) = if izh {
        v_in.push(("sqv".into(), 0.04));
        v_in.push(("v".into(), 5.0));
        (g_load, 0.0, 140.0 + soma.tonic_current)
    } else {
        // Adaptive LIF: Izhikevich linearised at rest (leak = -f'(E_L)).
        let lif_leak = (-(0.08 * rest + 5.0)).max(0.05) * g.tau_corr.recip();
        let leak = lif_leak + g_load;
        (
            leak,
            lif_leak * rest / leak,
            soma.b * rest + soma.tonic_current,
        )
    };
    let v_idx = b.add(
        "v".into(),
        BioRole::SomaMembrane,
        an,
        integ(v_leak, v_rest, rest, -120.0, soma.v_peak_mv + 5.0),
        v_const,
        mem,
        v_in,
    );
    b.reset_names[v_idx][0] = Some((
        "hillock".into(),
        ResetOn::Crossing,
        ResetMode::SetTo(soma.c),
    ));
    let u_idx = b.add(
        "u".into(),
        BioRole::Recovery,
        an,
        integ(soma.a, 0.0, soma.b * rest, -1000.0, 1000.0),
        0.0,
        sc(20.0, soma.b * rest),
        vec![("v".into(), soma.a * soma.b)],
    );
    b.reset_names[u_idx][0] = Some(("hillock".into(), ResetOn::Fire, ResetMode::Add(soma.d)));
    if theta_on {
        let th = b.add(
            "theta".into(),
            BioRole::AdaptiveThreshold,
            dom(g.adaptive_threshold),
            integ(1.0 / (at.tau_ms * g.tau_corr), 0.0, 0.0, at.min, at.max),
            0.0,
            sc(2.5, 0.0),
            vec![],
        );
        b.reset_names[th][0] = Some((
            "hillock".into(),
            ResetOn::Fire,
            ResetMode::Add(at.increment),
        ));
    }

    // ---- synaptic traces (integrators; event targets) ----
    for (&(site, rc), &count) in receptors.iter() {
        b.add(
            trace_name(site, rc),
            BioRole::SynapticTrace {
                receptor: rc,
                site: site.map(site_of_node).unwrap_or(Target::Soma),
            },
            trace_dom,
            integ(
                1.0 / tau_of(rc),
                0.0,
                0.0,
                if rc == Receptor::Bipolar { -1e6 } else { 0.0 },
                1e6,
            ),
            0.0,
            trace_scale(count),
            vec![],
        );
    }

    if opts.fpga_presum {
        b.presum_digital_inputs();
    }
    let (blocks, names) = b.finish()?;
    let path = if g.event_path_fpga {
        EventPath::Fpga {
            resolution_hw_s: opts.fpga_resolution_hw_s,
        }
    } else {
        EventPath::Host {
            resolution_hw_s: opts.host_resolution_hw_s,
        }
    };
    let mut events = Vec::with_capacity(evs.len());
    for e in &evs {
        let block = names[&trace_name(e.site, e.rc)];
        events.push(EventPort {
            synapse: e.syn,
            block,
            jump: e.jump,
            gate: if e.gated {
                names.get(&format!("gate_{}", site_name(e.site))).copied()
            } else {
                None
            },
            delay_ms: spec.synapses[e.syn].delay_ms,
            path,
            amplitude_bits: opts.event_amplitude_bits,
        });
    }
    let mut currents = vec![CurrentPort {
        target: Target::Soma,
        block: names["v"],
        gain: 1.0,
    }];
    for (ri, &ni) in ref_to_node.iter().enumerate() {
        currents.push(CurrentPort {
            target: Target::Compartment(ri),
            block: names[&node_name(ni)],
            gain: 1.0 / (nodes[ni].k * nodes[ni].mult),
        });
    }
    let probes = Probes {
        soma_v: names["v"],
        spike: names["hillock"],
        compartments: ref_to_node
            .iter()
            .map(|&ni| names.get(&node_name(ni)).copied())
            .collect(),
    };
    let mut provenance = BTreeMap::new();
    provenance.insert(
        "generator".into(),
        format!("aarnn-ames {} circuit-generator", env!("CARGO_PKG_VERSION")),
    );
    provenance.insert(
        "genome".into(),
        serde_json::to_string(g).map_err(|e| AmesError::json("genome", e))?,
    );
    let n_dig = blocks.iter().filter(|x| !x.domain.is_analogue()).count();
    let mut digital_interfaces = vec![
        DigitalInterface {
            name: "synaptic events".into(),
            kind: "event-in".into(),
            count: events.len() as u32,
            bits: opts.event_amplitude_bits,
        },
        DigitalInterface {
            name: "somatic spikes".into(),
            kind: "spike-out".into(),
            count: 1,
            bits: 1,
        },
    ];
    if n_dig > 0 {
        digital_interfaces.push(DigitalInterface {
            name: "FPGA state blocks".into(),
            kind: "fpga".into(),
            count: n_dig as u32,
            bits: opts.fpga_bits,
        });
    }
    let mut circuit = Circuit {
        schema: CIRCUIT_SCHEMA,
        name: format!("{}:{variant}", reference.name),
        variant: variant.into(),
        reference_id: reference.id.clone(),
        time_scale: ts,
        clocks: Vec::new(),
        blocks,
        events,
        currents,
        probes,
        constraints: vec![
            Constraint {
                kind: "signal-range".into(),
                detail: "analogue outputs within the device rails (<1% of samples clipped)".into(),
            },
            Constraint {
                kind: "biological-fidelity".into(),
                detail: "acceptance thresholds of fidelity_evaluator::AcceptanceThresholds on held-out stimuli".into(),
            },
        ],
        calibration: Vec::new(),
        digital_interfaces,
        provenance,
        autonull: g.autonull,
    };
    if let Some(n) = threshold_note {
        circuit.constraints.push(Constraint {
            kind: "spike-detection".into(),
            detail: n,
        });
    }
    if let Some(dev) = device {
        let rep = plan_clocks(&mut circuit, dev, 2f64.powf(g.log2_oversampling));
        for v in rep.violations {
            circuit.constraints.push(Constraint {
                kind: "clock-violation".into(),
                detail: v,
            });
        }
    }
    circuit.validate()?;
    Ok(circuit)
}
