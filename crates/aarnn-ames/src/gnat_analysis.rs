// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! GNAT analysis (AMES module `gnat-analysis`): the continuation of the GNAT
//! work below the neuron.
//!
//! The connectome explorer finds Graphical Neural Activity Threads between
//! neurons and proposes function-preserving removals. AMES applies the same
//! method, through the explorer's own code (`aarnn_explorer::gnat`:
//! `Adjacency::build`, `calibrate`, `analyse`, `depth_summary`,
//! `participation`), to the *inside* of a neuron:
//!
//! - nodes: afferent synapses, dendritic compartments, the soma;
//! - events: synaptic arrivals (spikes), compartment depolarisation events
//!   (graded-equivalent events, D-005 in the explorer), somatic spikes;
//! - edges, all in expected millivolts at the receiving node so synapses
//!   and cable share one unit: afferent -> compartment (peak PSP estimate
//!   from weight, attenuation, kinetics and the effective membrane time
//!   constant, capped by the driving force), compartment -> parent ->
//!   soma (voltage transfer of a compartment event across the axial
//!   conductance, AARNN forward gain at the trunk). Only
//!   positive, forward edges, as in `effective-delivery-v1`; inhibition and
//!   back-propagation stay in the simulation and are never treated as
//!   dispensable because they are absent from the graph.
//!
//! Compartments that rarely appear in soma-reaching threads, and branches
//! whose threads are interchangeable, become simplification *candidates*
//! (lump a branch to fewer compartments, share one equivalent circuit
//! across same-class branches, the minimum tier). GNATs only propose. AMES
//! then verifies each candidate electrophysiologically on held-out stimuli
//! with separate biological-fidelity and functional-equivalence verdicts,
//! and prices the survivors on the FPAA. A verified minimum tier is what the
//! kernel would program onto the FPAA.

use serde::{Deserialize, Serialize};

use aarnn_explorer::gnat::{
    self, Adjacency, Bounds, Calibration, DepthSummary, Event, EventKind, GnatParams, Norm,
};

use crate::biological_reference::{BiologicalReference, NeuronSpec, Sign, Target};
use crate::circuit_generator::{GeneratorOptions, Genome, branch_sizes, generate};
use crate::circuit_simulator::{CircuitSimConfig, simulate};
use crate::electrophysiology_model::Trace;
use crate::error::{AmesError, Result};
use crate::fidelity_evaluator::{AcceptanceThresholds, EvalContext, FidelityReport, evaluate};
use crate::fpaa_resource_model::FpaaDevice;
use crate::morphology_extractor::DendriteClass;
use crate::resource_estimator::{EnergyModel, estimate};
use crate::stimulus::Suite;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GnatConfig {
    pub tick_ms: f64,
    pub tau_ms: f64,
    pub threshold: f64,
    pub calibrate: bool,
    pub shuffles: u32,
    pub max_false_fraction: f64,
    pub seed: u64,
    /// A compartment whose soma-thread participation is below this fraction
    /// of its branch's best is a lumping candidate.
    pub low_participation: f64,
    pub max_events: usize,
}

impl Default for GnatConfig {
    fn default() -> Self {
        Self {
            // Compartment effective time constants are ~1-2 ms (leak plus
            // axial coupling), so the delivery kernel is short; the
            // network-level explorer uses longer synaptic scales.
            tick_ms: 0.25,
            tau_ms: 2.0,
            threshold: 0.05,
            calibrate: true,
            shuffles: 16,
            max_false_fraction: 0.05,
            seed: 1,
            low_participation: 0.35,
            max_events: 400_000,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompartmentParticipation {
    pub compartment: usize,
    pub id: String,
    pub branch: u32,
    pub events: u64,
    pub events_in_gnats: u64,
    /// GNATs that contain this compartment and a somatic spike.
    pub soma_threads: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SimplificationCandidate {
    pub id: String,
    pub description: String,
    pub comps_per_branch: Vec<u8>,
    pub share_branches: bool,
    pub evidence: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GnatAnalysis {
    pub method: String,
    pub params: GnatParams,
    pub calibration: Option<Calibration>,
    pub summary: DepthSummary,
    pub soma_threads: usize,
    pub participation: Vec<CompartmentParticipation>,
    pub candidates: Vec<SimplificationCandidate>,
    pub notes: Vec<String>,
}

/// Typical depolarisation carried by a compartment event (mV) when it is
/// delivered to the next node. Edge weights are expressed as expected
/// depolarisation at the postsynaptic node so synapses and cable coupling
/// share one unit; the circular-shift calibration then sets the threshold.
pub const EVENT_AMPLITUDE_MV: f64 = 10.0;

/// Effective membrane time constant of each compartment (ms): leak plus
/// axial coupling to parent and children.
fn tau_eff(spec: &NeuronSpec) -> (Vec<f64>, f64) {
    let n = spec.compartments.len();
    let mut g: Vec<f64> = spec.compartments.iter().map(|c| 1.0 / c.tau_m_ms).collect();
    let mut g_soma = (-(0.08 * spec.rest_mv + 5.0)).max(0.05);
    for (k, c) in spec.compartments.iter().enumerate() {
        match c.parent {
            None => {
                g[k] += c.coupling_per_ms * c.bap_gain;
                g_soma += c.coupling_per_ms * c.forward_gain;
            }
            Some(p) => {
                g[k] += c.coupling_per_ms;
                g[p] += c.coupling_per_ms;
            }
        }
    }
    ((0..n).map(|k| 1.0 / g[k]).collect(), 1.0 / g_soma)
}

/// Node layout: [synapses..., compartments..., soma].
fn build_graph(spec: &NeuronSpec) -> Adjacency {
    let s = spec.synapses.len();
    let c = spec.compartments.len();
    let soma = (s + c) as u32;
    let k = &spec.kinetics;
    let (tau_c, tau_s) = tau_eff(spec);
    let gsyn = k.synaptic_gain * k.excitability_gain;
    let gate_rest =
        crate::electrophysiology_model::nmda_gate(k.nmda_voltage_sensitivity, spec.rest_mv);
    let mut edges: Vec<(u32, u32, f64, u32)> = Vec::new();
    for (i, syn) in spec.synapses.iter().enumerate() {
        let (post, te) = match syn.target {
            Target::Soma => (soma, tau_s),
            Target::Compartment(j) => ((s + j) as u32, tau_c[j]),
        };
        let a = syn.weight * syn.attenuation * gsyn;
        // Expected peak depolarisation ~ I0 * min(tau_syn, tau_eff), capped
        // by the driving-force range.
        let (dv, cap, sign) = match syn.sign {
            Sign::Excitatory => (
                a * (1.0 - k.nmda_ratio) * k.ampa_tau_ms.min(te)
                    + a * k.nmda_ratio * gate_rest * k.nmda_tau_ms.min(te),
                (k.reversal_exc_mv - spec.rest_mv).abs(),
                1.0,
            ),
            Sign::Inhibitory => (
                a * k.gaba_tau_ms.min(te),
                (spec.rest_mv - k.reversal_inh_mv).abs().max(1.0),
                -1.0,
            ),
        };
        // Inhibition never creates a delivery edge (as in the explorer);
        // here it is also kept out of the normalisation, because a few
        // strong perisomatic synapses would otherwise swamp every
        // excitatory delivery in a single-neuron graph. It stays in the
        // simulation and in every fidelity test.
        if sign > 0.0 {
            edges.push((i as u32, post, dv.min(cap), 0));
        }
    }
    for (j, comp) in spec.compartments.iter().enumerate() {
        let (post, transfer) = match comp.parent {
            None => (soma, comp.coupling_per_ms * comp.forward_gain * tau_s),
            Some(p) => ((s + p) as u32, comp.coupling_per_ms * tau_c[p]),
        };
        // Cable propagation within one tick is ordered by microstep.
        edges.push((
            (s + j) as u32,
            post,
            transfer.min(1.0) * EVENT_AMPLITUDE_MV,
            0,
        ));
    }
    Adjacency::build(s + c + 1, &edges, Norm::L1Abs)
}

/// Events of one reference trace, offset by `t0_ticks`, sorted.
fn events_of(
    spec: &NeuronSpec,
    tr: &Trace,
    tick_ms: f64,
    t0_ticks: u64,
    next_id: &mut u64,
) -> Vec<Event> {
    let s = spec.synapses.len() as u32;
    let c = spec.compartments.len() as u32;
    let max_depth = spec.compartments.iter().map(|x| x.depth).max().unwrap_or(0);
    let tick = |t: f64| t0_ticks + (t / tick_ms).floor().max(0.0) as u64;
    let mut ev = Vec::new();
    let mut push = |t: f64, micro: u32, neuron: u32, kind: EventKind| {
        ev.push(Event {
            id: *next_id,
            tick: tick(t),
            micro,
            neuron,
            kind,
        });
        *next_id += 1;
    };
    for &(t, syn) in &tr.arrivals {
        if spec.synapses[syn as usize].sign == Sign::Excitatory {
            push(t, 0, syn, EventKind::Spike);
        }
    }
    for &(t, k) in &tr.comp_events {
        let depth = spec.compartments[k as usize].depth;
        // Distal compartments act first within a tick.
        push(
            t,
            1 + (max_depth - depth),
            s + k,
            EventKind::GradedEquivalent,
        );
    }
    for &t in &tr.spikes_ms {
        push(t, max_depth + 2, s + c, EventKind::Spike);
    }
    ev.sort_by_key(|e| (e.tick, e.micro, e.neuron, e.id));
    ev
}

/// Run GNAT analysis on reference traces (one window per stimulus,
/// separated by a gap longer than any horizon).
pub fn analyse(
    reference: &BiologicalReference,
    traces: &[Trace],
    cfg: &GnatConfig,
) -> Result<GnatAnalysis> {
    let spec = &reference.spec;
    if spec.compartments.is_empty() {
        return Err(AmesError::Gnat(
            "the reference has no dendritic compartments".into(),
        ));
    }
    let adj = build_graph(spec);
    let gap = ((cfg.tau_ms * 20.0) / cfg.tick_ms).ceil() as u64 + 1;
    let mut events = Vec::new();
    let mut t0 = 0u64;
    let mut id = 0u64;
    for tr in traces {
        events.extend(events_of(spec, tr, cfg.tick_ms, t0, &mut id));
        t0 += (tr.duration_ms / cfg.tick_ms).ceil() as u64 + gap;
    }
    if events.len() > cfg.max_events {
        return Err(AmesError::Limit(format!(
            "{} GNAT events; the limit is {}",
            events.len(),
            cfg.max_events
        )));
    }
    let window = Bounds::whole_run(t0);
    let mut params = GnatParams {
        tau_ms: cfg.tau_ms,
        dt_ms: cfg.tick_ms,
        threshold: cfg.threshold,
    };
    let mut notes = Vec::new();
    let calibration = if cfg.calibrate {
        let c = gnat::calibrate(
            &adj,
            &events,
            &params,
            window,
            cfg.shuffles,
            cfg.seed,
            cfg.max_false_fraction,
        )
        .map_err(|e| AmesError::Gnat(e.to_string()))?;
        if c.status == "calibrated" {
            params.threshold = c.suggested_threshold.clamp(1e-6, 1.0);
        } else {
            notes.push(format!(
                "threshold calibration status `{}`; kept {}",
                c.status, cfg.threshold
            ));
        }
        Some(c)
    } else {
        None
    };
    let result = gnat::analyse(&adj, &events, &params, window, gnat::METHOD_GRADED)
        .map_err(|e| AmesError::Gnat(e.to_string()))?;
    let summary = gnat::depth_summary(&result);
    let n_nodes = adj.incoming.len();
    let part = gnat::participation(&result, &events, n_nodes);
    let s = spec.synapses.len();
    let soma = (s + spec.compartments.len()) as u32;
    let mut soma_threads = vec![0u32; spec.compartments.len()];
    let mut n_soma_threads = 0usize;
    for comp in &result.components {
        if comp.neurons.contains(&soma) {
            n_soma_threads += 1;
            for &nrn in &comp.neurons {
                let k = nrn as usize;
                if k >= s && k < s + spec.compartments.len() {
                    soma_threads[k - s] += 1;
                }
            }
        }
    }
    let mut counts = vec![0u64; spec.compartments.len()];
    for e in &events {
        let k = e.neuron as usize;
        if k >= s && k < s + spec.compartments.len() {
            counts[k - s] += 1;
        }
    }
    let participation: Vec<CompartmentParticipation> = spec
        .compartments
        .iter()
        .enumerate()
        .map(|(k, c)| CompartmentParticipation {
            compartment: k,
            id: c.id.clone(),
            branch: c.branch,
            events: counts[k],
            events_in_gnats: part[s + k].0,
            soma_threads: soma_threads[k],
        })
        .collect();
    if n_soma_threads == 0 {
        notes.push(
            "no GNAT reaches the soma at the calibrated threshold: somatic spikes arise from summation of many weak deliveries, so GNATs give no licence to remove compartments; candidates come from compartment-level participation and are verified like any other".into(),
        );
    }
    let candidates = propose(spec, &participation, cfg);
    Ok(GnatAnalysis {
        method: format!("{} (compartment level, AMES)", gnat::METHOD_GRADED),
        params,
        calibration,
        summary,
        soma_threads: n_soma_threads,
        participation,
        candidates,
        notes,
    })
}

fn propose(
    spec: &NeuronSpec,
    part: &[CompartmentParticipation],
    cfg: &GnatConfig,
) -> Vec<SimplificationCandidate> {
    let sizes = branch_sizes(spec);
    let branches = spec.branch_ids();
    let mut out = Vec::new();
    // Per branch: keep compartments up to the most distal one whose soma-
    // thread participation reaches `low_participation` of the branch best.
    let mut keep = sizes.clone();
    let mut evidence = Vec::new();
    // Prefer soma-reaching threads; without any, fall back to plain GNAT
    // participation. A compartment is only lumped when the threads give
    // evidence (it is outside every thread while a sibling is inside).
    let any_soma = part.iter().any(|p| p.soma_threads > 0);
    let score = |k: usize| -> u64 {
        if any_soma {
            u64::from(part[k].soma_threads)
        } else {
            part[k].events_in_gnats
        }
    };
    for (bi, &b) in branches.iter().enumerate() {
        let comps = spec.branch_compartments(b);
        let best = comps.iter().map(|&k| score(k)).max().unwrap_or(0);
        if best == 0 {
            evidence.push(format!("branch {b}: no thread participation, kept whole"));
            continue;
        }
        let mut needed = 1usize;
        for (pos, &k) in comps.iter().enumerate() {
            if score(k) as f64 >= cfg.low_participation * best as f64 {
                needed = pos + 1;
            }
        }
        // A compartment chain with few distinct roles keeps at most the
        // number of participating compartments.
        keep[bi] = needed.clamp(1, comps.len()) as u8;
        evidence.push(format!(
            "branch {b}: {} {:?}",
            if any_soma {
                "soma-thread participation"
            } else {
                "GNAT participation (no thread reaches the soma)"
            },
            comps.iter().map(|&k| score(k)).collect::<Vec<_>>()
        ));
    }
    if keep != sizes {
        out.push(SimplificationCandidate {
            id: "gnat-lump-low-participation".into(),
            description: "lump compartments whose soma-reaching thread participation is low".into(),
            comps_per_branch: keep.clone(),
            share_branches: false,
            evidence: evidence.join("; "),
        });
    }
    // Same-class branches with similar participation profiles share one
    // equivalent circuit (Rall equivalent cylinder).
    let mut similar = true;
    for class in [DendriteClass::Basal, DendriteClass::Apical] {
        let profiles: Vec<Vec<f64>> = branches
            .iter()
            .filter(|&&b| spec.compartments[spec.branch_compartments(b)[0]].class == class)
            .map(|&b| {
                let comps = spec.branch_compartments(b);
                let tot: f64 = comps.iter().map(|&k| score(k) as f64).sum::<f64>().max(1.0);
                comps.iter().map(|&k| score(k) as f64 / tot).collect()
            })
            .collect();
        for w in profiles.windows(2) {
            let d: f64 = w[0].iter().zip(&w[1]).map(|(a, b)| (a - b).abs()).sum();
            if d > 0.3 {
                similar = false;
            }
        }
    }
    if similar {
        out.push(SimplificationCandidate {
            id: "gnat-share-branches".into(),
            description: "same-class branches with interchangeable thread profiles share one equivalent circuit".into(),
            comps_per_branch: keep.clone(),
            share_branches: true,
            evidence: "per-class thread-participation profiles differ by <= 0.3 (L1)".into(),
        });
    }
    // The minimum tier: one compartment per branch, branches shared.
    out.push(SimplificationCandidate {
        id: "gnat-minimum-tier".into(),
        description: "one compartment per branch, same-class branches shared (minimum tier)".into(),
        comps_per_branch: vec![1; sizes.len()],
        share_branches: true,
        evidence: "always tested: the cheapest structure the GNAT tiers allow".into(),
    });
    out.dedup_by(|a, b| {
        a.comps_per_branch == b.comps_per_branch && a.share_branches == b.share_branches
    });
    out
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CandidateVerdict {
    pub candidate: SimplificationCandidate,
    pub compartments: usize,
    /// Ideal continuous-time structure vs the reference (is the reduced
    /// *biology* equivalent?), held-out split.
    pub structural: FidelityReport,
    /// The same structure realised on the device model (SIMULATED).
    pub on_device_chips: u32,
    pub on_device_energy_j_per_bio_s: f64,
}

/// Verify GNAT candidates: GNATs propose, AMES decides.
pub fn verify(
    reference: &BiologicalReference,
    analysis: &GnatAnalysis,
    heldout: &Suite,
    heldout_ref: &[Trace],
    thresholds: &AcceptanceThresholds,
    device: &dyn FpaaDevice,
) -> Result<Vec<CandidateVerdict>> {
    let spec = &reference.spec;
    let ctx = EvalContext::of(spec);
    let mut out = Vec::new();
    for cand in &analysis.candidates {
        let mut g = Genome::ideal(spec);
        g.comps_per_branch = cand.comps_per_branch.clone();
        g.share_branches = cand.share_branches;
        let c = generate(reference, &g, &GeneratorOptions::default(), None, &cand.id)?;
        let traces: Vec<Trace> = heldout
            .stimuli
            .iter()
            .map(|s| simulate(&c, spec, s, &CircuitSimConfig::ideal()))
            .collect::<Result<_>>()?;
        let structural = evaluate(heldout, heldout_ref, &traces, &ctx, thresholds)?;
        let dev_c = generate(
            reference,
            &g,
            &GeneratorOptions::default(),
            Some(device.model()),
            &cand.id,
        )?;
        let est = estimate(&dev_c, device, &EnergyModel::default(), u32::MAX);
        let compartments = dev_c
            .blocks
            .iter()
            .filter(|b| matches!(b.role, crate::circuit_ir::BioRole::DendriticMembrane { .. }))
            .count();
        out.push(CandidateVerdict {
            candidate: cand.clone(),
            compartments,
            structural,
            on_device_chips: est.chips,
            on_device_energy_j_per_bio_s: est.energy_j_per_bio_s,
        });
    }
    Ok(out)
}
