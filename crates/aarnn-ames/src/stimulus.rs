// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Stimulus suites. Every implementation (digital reference, FPAA circuit,
//! hybrid, reduced) receives exactly the same [`Stimulus`] objects.
//!
//! Two disjoint splits:
//! - `train`: the only stimuli the optimisation engine ever sees;
//! - `held-out`: previously unseen sequences used for the verdicts. They
//!   differ in seed namespace *and* in kind (rate-modulated and correlated
//!   synaptic drive, unseen current amplitudes, the other dendritic branch
//!   class, unseen perturbation phases), so a circuit cannot pass by fitting
//!   one dataset.

use serde::{Deserialize, Serialize};

use crate::biological_reference::{NeuronSpec, Sign, Target};
use crate::error::{AmesError, Result};
use crate::util;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum Split {
    Train,
    HeldOut,
}

/// What a stimulus is for (selects the fidelity metrics computed on it).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "protocol")]
pub enum Protocol {
    /// Spike-train input/output: coincidence factor, van Rossum distance,
    /// membrane-trajectory error.
    SynapticDrive { pattern: String },
    /// Somatic current step: F-I curve and adaptation index.
    CurrentStep { amplitude: f64 },
    /// k inputs onto the distal compartment of one branch: dendritic
    /// integration (synchronous vs asynchronous).
    DendriticIntegration {
        branch: u32,
        inputs: u32,
        synchronous: bool,
    },
    /// Tonic firing, optionally with a brief pulse at `phase` of an
    /// inter-spike interval: perturbation (phase) response.
    Perturbation {
        tonic: f64,
        phase: Option<f64>,
        pulse_ms: f64,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CurrentPulse {
    pub start_ms: f64,
    pub end_ms: f64,
    pub amplitude: f64,
    pub target: Target,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Stimulus {
    pub id: String,
    pub split: Split,
    pub protocol: Protocol,
    pub duration_ms: f64,
    /// (presynaptic spike time in ms, synapse index), sorted. Delays are
    /// applied by the implementation under test, as in the biology.
    pub spikes: Vec<(f64, u32)>,
    pub currents: Vec<CurrentPulse>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SuiteSize {
    /// CI/integration-test budget.
    Small,
    /// The documented first-experiment budget.
    Full,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Suite {
    pub split: Split,
    pub size: SuiteSize,
    pub seed: u64,
    pub stimuli: Vec<Stimulus>,
    /// Content hash of the stimuli (recorded with every verdict).
    pub hash: String,
}

pub const MAX_STIMULUS_MS: f64 = 20_000.0;
pub const MAX_SPIKES_PER_STIMULUS: usize = 2_000_000;

impl Stimulus {
    pub fn validate(&self, spec: &NeuronSpec) -> Result<()> {
        if !(self.duration_ms.is_finite()
            && self.duration_ms > 0.0
            && self.duration_ms <= MAX_STIMULUS_MS)
        {
            return Err(AmesError::Limit(format!(
                "stimulus {} lasts {} ms; allowed (0, {MAX_STIMULUS_MS}]",
                self.id, self.duration_ms
            )));
        }
        if self.spikes.len() > MAX_SPIKES_PER_STIMULUS {
            return Err(AmesError::Limit(format!(
                "stimulus {} has {} spikes",
                self.id,
                self.spikes.len()
            )));
        }
        let n = spec.synapses.len() as u32;
        let mut last = f64::NEG_INFINITY;
        for &(t, s) in &self.spikes {
            if s >= n || !t.is_finite() || t < 0.0 || t < last {
                return Err(AmesError::invalid(format!(
                    "stimulus {}: spike ({t}, {s}) is out of range or unsorted",
                    self.id
                )));
            }
            last = t;
        }
        for c in &self.currents {
            if !(c.start_ms.is_finite() && c.end_ms.is_finite() && c.amplitude.is_finite())
                || c.end_ms < c.start_ms
            {
                return Err(AmesError::invalid(format!(
                    "stimulus {}: malformed current pulse",
                    self.id
                )));
            }
            if let Target::Compartment(i) = c.target
                && i >= spec.compartments.len()
            {
                return Err(AmesError::invalid(format!(
                    "stimulus {}: current targets missing compartment {i}",
                    self.id
                )));
            }
        }
        Ok(())
    }

    /// Current injected at `target` at time `t`.
    pub fn current_at(&self, target: Target, t: f64) -> f64 {
        self.currents
            .iter()
            .filter(|c| c.target == target && t >= c.start_ms && t < c.end_ms)
            .map(|c| c.amplitude)
            .sum()
    }
}

fn poisson_train(rng: &mut fastrand::Rng, rate_hz: f64, t0: f64, t1: f64) -> Vec<f64> {
    let mut out = Vec::new();
    if rate_hz <= 0.0 {
        return out;
    }
    let mut t = t0;
    loop {
        t += -(rng.f64().max(1e-12)).ln() * 1000.0 / rate_hz;
        if t >= t1 {
            break;
        }
        out.push(t);
    }
    out
}

/// Inhomogeneous Poisson by thinning: rate(t) = r (1 + depth sin(2 pi f t)).
fn modulated_train(
    rng: &mut fastrand::Rng,
    rate_hz: f64,
    depth: f64,
    freq_hz: f64,
    t1: f64,
) -> Vec<f64> {
    let peak = rate_hz * (1.0 + depth);
    poisson_train(rng, peak, 0.0, t1)
        .into_iter()
        .filter(|&t| {
            let r = rate_hz * (1.0 + depth * (std::f64::consts::TAU * freq_hz * t / 1000.0).sin());
            rng.f64() * peak < r
        })
        .collect()
}

fn sorted(mut v: Vec<(f64, u32)>) -> Vec<(f64, u32)> {
    v.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    v
}

fn drive(
    spec: &NeuronSpec,
    id: String,
    split: Split,
    pattern: &str,
    rates: (f64, f64),
    duration_ms: f64,
    seed: u64,
) -> Stimulus {
    let mut rng = fastrand::Rng::with_seed(seed);
    let mut spikes = Vec::new();
    // Shared "mother" train for correlated input (Kuhn et al. 2003 style).
    let mother = poisson_train(&mut rng, rates.0 * 4.0, 0.0, duration_ms);
    for (i, s) in spec.synapses.iter().enumerate() {
        let rate = match s.sign {
            Sign::Excitatory => rates.0,
            Sign::Inhibitory => rates.1,
        };
        let times = match pattern {
            "modulated" => modulated_train(&mut rng, rate, 0.8, 4.0, duration_ms),
            "correlated" if s.sign == Sign::Excitatory => {
                // Each afferent copies a mother spike (rate 4 r) with
                // p = 0.25, so its own rate is r and pairwise correlation
                // is 0.25 (Kuhn, Aertsen and Rotter 2003).
                mother
                    .iter()
                    .copied()
                    .filter(|_| rng.f64() < 0.25)
                    .collect()
            }
            _ => poisson_train(&mut rng, rate, 0.0, duration_ms),
        };
        spikes.extend(times.into_iter().map(|t| (t, i as u32)));
    }
    Stimulus {
        id,
        split,
        protocol: Protocol::SynapticDrive {
            pattern: pattern.into(),
        },
        duration_ms,
        spikes: sorted(spikes),
        currents: Vec::new(),
    }
}

fn step(id: String, split: Split, amplitude: f64, duration_ms: f64) -> Stimulus {
    Stimulus {
        id,
        split,
        protocol: Protocol::CurrentStep { amplitude },
        duration_ms: duration_ms + 150.0,
        spikes: Vec::new(),
        currents: vec![CurrentPulse {
            start_ms: 50.0,
            end_ms: 50.0 + duration_ms,
            amplitude,
            target: Target::Soma,
        }],
    }
}

/// Excitatory synapses on the most distal compartment of `branch`.
fn distal_exc(spec: &NeuronSpec, branch: u32) -> Vec<u32> {
    let comps = spec.branch_compartments(branch);
    let Some(&distal) = comps.last() else {
        return Vec::new();
    };
    spec.synapses
        .iter()
        .enumerate()
        .filter(|(_, s)| s.sign == Sign::Excitatory && s.target == Target::Compartment(distal))
        .map(|(i, _)| i as u32)
        .collect()
}

fn dendritic(
    spec: &NeuronSpec,
    split: Split,
    branch: u32,
    k: u32,
    synchronous: bool,
) -> Option<Stimulus> {
    let syn = distal_exc(spec, branch);
    if syn.is_empty() {
        return None;
    }
    let spikes = (0..k)
        .map(|j| {
            let t = if synchronous {
                20.0
            } else {
                20.0 + 15.0 * f64::from(j)
            };
            (t, syn[j as usize % syn.len()])
        })
        .collect();
    Some(Stimulus {
        id: format!(
            "{}-dend-b{branch}-k{k}-{}",
            split_tag(split),
            if synchronous { "sync" } else { "async" }
        ),
        split,
        protocol: Protocol::DendriticIntegration {
            branch,
            inputs: k,
            synchronous,
        },
        duration_ms: 160.0,
        spikes: sorted(spikes),
        currents: Vec::new(),
    })
}

fn perturb(split: Split, tonic: f64, phase: Option<f64>, period_hint_ms: f64) -> Stimulus {
    let duration_ms = 700.0;
    let mut currents = vec![CurrentPulse {
        start_ms: 0.0,
        end_ms: duration_ms,
        amplitude: tonic,
        target: Target::Soma,
    }];
    if let Some(p) = phase {
        // The pulse is placed at a fixed absolute time; each implementation's
        // response is measured against its own unperturbed run, so the
        // metric is a spike advance, not a match to the reference's phase.
        let t = 400.0 + p * period_hint_ms;
        currents.push(CurrentPulse {
            start_ms: t,
            end_ms: t + 1.0,
            amplitude: 40.0,
            target: Target::Soma,
        });
    }
    Stimulus {
        id: match phase {
            Some(p) => format!("{}-prc-t{tonic}-p{p:.2}", split_tag(split)),
            None => format!("{}-prc-t{tonic}-unperturbed", split_tag(split)),
        },
        split,
        protocol: Protocol::Perturbation {
            tonic,
            phase,
            pulse_ms: 1.0,
        },
        duration_ms,
        spikes: Vec::new(),
        currents,
    }
}

fn split_tag(s: Split) -> &'static str {
    match s {
        Split::Train => "train",
        Split::HeldOut => "heldout",
    }
}

/// Build one split. `seed` is the run seed; the two splits draw from
/// disjoint seed namespaces.
pub fn build_suite(spec: &NeuronSpec, split: Split, size: SuiteSize, seed: u64) -> Result<Suite> {
    let ns = util::mix(seed, util::tag(split_tag(split)));
    let full = size == SuiteSize::Full;
    let drive_ms = if full { 2000.0 } else { 800.0 };
    let mut stimuli = Vec::new();
    let drives: Vec<(&str, (f64, f64))> = match split {
        Split::Train => {
            let mut v = vec![("poisson", (8.0, 12.0)), ("poisson", (14.0, 20.0))];
            if full {
                v.push(("poisson", (5.0, 8.0)));
            }
            v
        }
        Split::HeldOut => {
            let mut v = vec![("modulated", (10.0, 14.0)), ("correlated", (10.0, 14.0))];
            if full {
                v.push(("poisson", (11.0, 16.0)));
            }
            v
        }
    };
    for (i, (pattern, rates)) in drives.into_iter().enumerate() {
        stimuli.push(drive(
            spec,
            format!("{}-drive-{pattern}-{i}", split_tag(split)),
            split,
            pattern,
            rates,
            drive_ms,
            util::mix(ns, i as u64),
        ));
    }
    let amps: Vec<f64> = match (split, full) {
        (Split::Train, true) => vec![5.0, 8.0, 14.0, 22.0],
        (Split::Train, false) => vec![6.0, 14.0],
        (Split::HeldOut, true) => vec![6.5, 11.0, 18.0, 26.0],
        (Split::HeldOut, false) => vec![9.0, 18.0],
    };
    for a in amps {
        stimuli.push(step(
            format!("{}-step-{a}", split_tag(split)),
            split,
            a,
            if full { 600.0 } else { 400.0 },
        ));
    }
    // Dendritic integration: train uses the first basal-class branch,
    // held-out the first branch of the other class (or the last branch).
    let branches = spec.branch_ids();
    if !branches.is_empty() {
        let first_class = spec.compartments[spec.branch_compartments(branches[0])[0]].class;
        let other = branches
            .iter()
            .copied()
            .find(|&b| spec.compartments[spec.branch_compartments(b)[0]].class != first_class)
            .unwrap_or(*branches.last().unwrap_or(&branches[0]));
        let b = match split {
            Split::Train => branches[0],
            Split::HeldOut => other,
        };
        let ks: &[u32] = if full { &[1, 2, 4, 6] } else { &[1, 4] };
        for &k in ks {
            for sync in [true, false] {
                if k == 1 && !sync {
                    continue;
                }
                if let Some(s) = dendritic(spec, split, b, k, sync) {
                    stimuli.push(s);
                }
            }
        }
    }
    let (tonic, phases): (f64, Vec<f64>) = match (split, full) {
        (Split::Train, true) => (9.0, vec![0.2, 0.5, 0.8]),
        (Split::Train, false) => (9.0, vec![0.5]),
        (Split::HeldOut, true) => (12.0, vec![0.35, 0.65, 0.9]),
        (Split::HeldOut, false) => (12.0, vec![0.65]),
    };
    stimuli.push(perturb(split, tonic, None, 60.0));
    for p in phases {
        stimuli.push(perturb(split, tonic, Some(p), 60.0));
    }
    for s in &stimuli {
        s.validate(spec)?;
    }
    let hash = util::content_hash(&stimuli)?;
    Ok(Suite {
        split,
        size,
        seed,
        stimuli,
        hash,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::biological_reference::{CanonicalOptions, canonical};

    #[test]
    fn splits_are_disjoint_and_deterministic() {
        let r = canonical(&CanonicalOptions::default()).unwrap();
        let a = build_suite(&r.spec, Split::Train, SuiteSize::Small, 7).unwrap();
        let b = build_suite(&r.spec, Split::HeldOut, SuiteSize::Small, 7).unwrap();
        let a2 = build_suite(&r.spec, Split::Train, SuiteSize::Small, 7).unwrap();
        assert_eq!(a.hash, a2.hash);
        assert_ne!(a.hash, b.hash);
        let ids: std::collections::HashSet<_> = a.stimuli.iter().map(|s| &s.id).collect();
        assert!(b.stimuli.iter().all(|s| !ids.contains(&s.id)));
        let hashes: std::collections::HashSet<String> = a
            .stimuli
            .iter()
            .map(|s| util::content_hash(&s.spikes).unwrap())
            .collect();
        assert!(
            b.stimuli
                .iter()
                .filter(|s| !s.spikes.is_empty())
                .all(|s| !hashes.contains(&util::content_hash(&s.spikes).unwrap()))
        );
    }

    #[test]
    fn rejects_bad_stimuli() {
        let r = canonical(&CanonicalOptions::default()).unwrap();
        let mut s = build_suite(&r.spec, Split::Train, SuiteSize::Small, 1)
            .unwrap()
            .stimuli
            .remove(0);
        s.spikes.push((1.0, 9999));
        assert!(s.validate(&r.spec).is_err());
    }
}
