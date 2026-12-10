// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Multi-compartment electrophysiology reference model (AMES module
//! `electrophysiology-model`).
//!
//! This is the digital AARNN neuron with its dendrite made explicit:
//!
//! - soma: the engine's Izhikevich transition (`neuron_kernels::izh_transition`
//!   semantics: Euler sub-steps no longer than `izh_substep_ms`, `u` updated
//!   from the new `v`, the adaptive-threshold offset subtracted from the input
//!   current, absolute refractoriness that still resets a blocked crossing);
//! - synapses: the engine's AMPA/NMDA/GABA filter
//!   (`aarnn::dynamics::apply_synaptic_filter`) in its legacy form, with the
//!   NMDA sigmoid gate on each deposit evaluated at the *local* compartment
//!   voltage instead of the soma (the engine's default is now the Mg2+
//!   block on the NMDA current; this reference keeps the form its recorded
//!   results were produced with);
//! - active dendrites: the engine's calcium/plateau kernel
//!   (`aarnn::dynamics::apply_active_dendritic_compartment`) applied per
//!   compartment, in a step-size-independent form that equals the engine at
//!   its native 1 ms step (tested below against the engine function);
//! - passive cable: each compartment is an RC membrane (capacitance 1, so
//!   currents are in the Izhikevich current unit) coupled to its parent and
//!   children; AARNN forward/bAP gains act on the trunk-soma junction;
//! - driving force: synaptic currents scale with (E - V), normalised to the
//!   AARNN current at rest, using AARNN's reversal potentials (an AMES
//!   extension that keeps compartment voltages physiological);
//! - delays: per-synapse axonal + bouton delays from the reference.
//!
//! Two configurations matter. [`SimConfig::reference`] (0.05 ms step) is the
//! ground truth every implementation is scored against.
//! [`SimConfig::aarnn_production`] (1 ms step, 0.5 ms Izhikevich sub-steps,
//! arrivals quantised to the step) is variant (a) of the first experiment:
//! the fully digital AARNN implementation as the engine runs it.

use serde::{Deserialize, Serialize};

use crate::biological_reference::{ActiveDendrite, NeuronSpec, Sign, Target};
use crate::error::{AmesError, Result};
use crate::stimulus::Stimulus;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SimConfig {
    pub dt_ms: f64,
    pub izh_substep_ms: f64,
    /// Quantise synaptic arrivals up to this grid (0 = exact).
    pub event_quantum_ms: f64,
    pub record_dt_ms: f64,
    /// Interpolate somatic spike times inside a step (fine reference only).
    pub interpolate_spikes: bool,
    /// Depolarisation above rest that counts as a dendritic event (GNAT).
    pub dendritic_event_mv: f64,
}

pub const RECORD_DT_MS: f64 = 0.5;

impl SimConfig {
    pub fn reference() -> Self {
        Self {
            dt_ms: 0.05,
            izh_substep_ms: 0.05,
            event_quantum_ms: 0.0,
            record_dt_ms: RECORD_DT_MS,
            interpolate_spikes: true,
            dendritic_event_mv: 3.0,
        }
    }

    pub fn aarnn_production() -> Self {
        Self {
            dt_ms: 1.0,
            izh_substep_ms: 0.5,
            event_quantum_ms: 1.0,
            record_dt_ms: RECORD_DT_MS,
            interpolate_spikes: false,
            dendritic_event_mv: 3.0,
        }
    }

    fn validate(&self) -> Result<()> {
        for (n, v) in [
            ("dt_ms", self.dt_ms),
            ("izh_substep_ms", self.izh_substep_ms),
            ("record_dt_ms", self.record_dt_ms),
        ] {
            if !(v.is_finite() && v > 0.0 && v <= 10.0) {
                return Err(AmesError::invalid(format!("{n} must be in (0, 10] ms")));
            }
        }
        if self.dt_ms < 0.001 {
            return Err(AmesError::Limit("dt_ms below 1 us".into()));
        }
        Ok(())
    }
}

/// Recorded response of one implementation to one stimulus.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Trace {
    pub record_dt_ms: f64,
    pub duration_ms: f64,
    pub soma_v: Vec<f32>,
    /// Indexed by reference compartment.
    pub comp_v: Vec<Vec<f32>>,
    pub spikes_ms: Vec<f64>,
    /// (time, compartment) upward crossings of rest + `dendritic_event_mv`.
    pub comp_events: Vec<(f64, u32)>,
    /// (arrival time, synapse) after delays.
    pub arrivals: Vec<(f64, u32)>,
    /// Fraction of analogue samples clipped at a rail (circuits only).
    pub saturation_fraction: f64,
}

/// The legacy NMDA input gate of `aarnn::dynamics::apply_synaptic_filter`
/// (`aarnn::dynamics::legacy_nmda_input_gate`).
pub fn nmda_gate(sensitivity: f64, v_mv: f64) -> f64 {
    if sensitivity > 0.0 {
        let x = (sensitivity * (v_mv + 40.0)).clamp(-60.0, 60.0);
        1.0 / (1.0 + (-x).exp())
    } else {
        1.0
    }
}

/// The engine's active-dendrite update for a step of `h_ms`. At h = 1 ms it
/// equals `apply_active_dendritic_compartment` (the engine adds
/// `influx * drive` once per 1 ms step; here the influx is a rate per ms).
pub fn active_dendrite_step(
    curr: &mut f64,
    ca: &mut f64,
    plateau: &mut f64,
    h_ms: f64,
    d: &ActiveDendrite,
    branching_gain: f64,
) {
    if !d.enabled {
        return;
    }
    let h = h_ms.max(0.001);
    let ca_decay = (-h / d.ca_tau_ms.max(1.0)).exp();
    let pl_decay = (-h / d.plateau_tau_ms.max(1.0)).exp();
    if d.ca_influx_gain <= 0.0 || d.plateau_gain <= 0.0 {
        return;
    }
    let bf = branching_gain.clamp(1.0, 3.0);
    let drive = 0.75 * curr.max(0.0);
    *ca = (*ca * ca_decay + d.ca_influx_gain * drive * h).clamp(0.0, 1.0e6);
    let over = (*ca - d.plateau_threshold).max(0.0);
    let trigger = over / (1.0 + over);
    *plateau = (*plateau * pl_decay + trigger * (1.0 - pl_decay)).clamp(0.0, 1.0);
    let gain = (1.0 + d.plateau_gain * *plateau * bf).clamp(1.0, 3.0);
    if *curr >= 0.0 {
        *curr *= gain;
    } else {
        *curr *= 1.0 + 0.25 * (gain - 1.0);
    }
}

#[derive(Debug, Clone, Default)]
struct Syn {
    ampa: f64,
    nmda: f64,
    gaba: f64,
}

/// Arrival schedule: (arrival ms, synapse), sorted.
pub fn arrivals(spec: &NeuronSpec, stim: &Stimulus, quantum_ms: f64) -> Vec<(f64, u32)> {
    let mut a: Vec<(f64, u32)> = stim
        .spikes
        .iter()
        .map(|&(t, s)| {
            let mut t = t + spec.synapses[s as usize].delay_ms;
            if quantum_ms > 0.0 {
                t = (t / quantum_ms).ceil() * quantum_ms;
            }
            (t, s)
        })
        .collect();
    a.sort_by(|x, y| x.0.total_cmp(&y.0).then(x.1.cmp(&y.1)));
    a
}

/// Simulate the reference neuron. Deterministic; no randomness.
pub fn simulate(spec: &NeuronSpec, stim: &Stimulus, cfg: &SimConfig) -> Result<Trace> {
    cfg.validate()?;
    stim.validate(spec)?;
    let n = spec.compartments.len();
    let h = cfg.dt_ms;
    let steps = (stim.duration_ms / h).ceil() as usize;
    let rec_every = (cfg.record_dt_ms / h).round().max(1.0) as usize;
    let n_rec = (stim.duration_ms / cfg.record_dt_ms).floor() as usize;
    let rest = spec.rest_mv;
    let k = &spec.kinetics;
    let syn_gain = k.synaptic_gain * k.excitability_gain;
    let decay = |tau: f64| (-h / tau.max(1e-6)).exp();
    let (d_ampa, d_nmda, d_gaba) = (
        decay(k.ampa_tau_ms),
        decay(k.nmda_tau_ms),
        decay(k.gaba_tau_ms),
    );
    let s = &spec.soma;
    let at = &s.adaptive_threshold;
    let d_theta = decay(at.tau_ms);
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (i, c) in spec.compartments.iter().enumerate() {
        if let Some(p) = c.parent {
            children[p].push(i);
        }
    }
    let arr = arrivals(spec, stim, cfg.event_quantum_ms);
    let mut next_arr = 0usize;

    let mut v = rest;
    let mut u = s.b * rest;
    let mut theta = 0.0f64;
    let mut refr_until = f64::NEG_INFINITY;
    let mut vd = vec![rest; n];
    let mut vd_new = vec![rest; n];
    let mut syn = vec![Syn::default(); n];
    let mut soma_syn = Syn::default();
    let mut ca = vec![0.0f64; n];
    let mut plat = vec![0.0f64; n];
    let mut armed = vec![true; n];
    let mut tr = Trace {
        record_dt_ms: cfg.record_dt_ms,
        duration_ms: stim.duration_ms,
        soma_v: Vec::with_capacity(n_rec),
        comp_v: vec![Vec::with_capacity(n_rec); n],
        arrivals: arr.clone(),
        ..Default::default()
    };
    let sub_n = ((h / cfg.izh_substep_ms).ceil() as u32).clamp(1, 64);
    let hs = h / f64::from(sub_n);

    for step in 0..steps {
        let t = step as f64 * h;
        if step % rec_every == 0 && tr.soma_v.len() < n_rec {
            tr.soma_v.push(v.min(s.v_peak_mv) as f32);
            for (i, x) in vd.iter().enumerate() {
                tr.comp_v[i].push(*x as f32);
            }
        }
        // 1. Deliver arrivals in [t, t + h).
        while next_arr < arr.len() && arr[next_arr].0 < t + h {
            let (_, si) = arr[next_arr];
            next_arr += 1;
            let site = &spec.synapses[si as usize];
            let amount = site.weight * site.attenuation;
            let (st, vloc) = match site.target {
                Target::Soma => (&mut soma_syn, v),
                Target::Compartment(c) => (&mut syn[c], vd[c]),
            };
            match site.sign {
                Sign::Excitatory => {
                    st.ampa += amount * (1.0 - k.nmda_ratio);
                    st.nmda += amount * k.nmda_ratio * nmda_gate(k.nmda_voltage_sensitivity, vloc);
                }
                Sign::Inhibitory => st.gaba += amount,
            }
        }
        // 2. Synaptic currents (+ active dendrite) and dendritic update.
        for i in 0..n {
            let c = &spec.compartments[i];
            let mut isyn = ((syn[i].ampa + syn[i].nmda) * k.df_exc(vd[i], rest)
                - syn[i].gaba * k.df_inh(vd[i], rest))
                * syn_gain;
            active_dendrite_step(
                &mut isyn,
                &mut ca[i],
                &mut plat[i],
                h,
                &spec.dendrite,
                c.branching_gain,
            );
            let iext = stim.current_at(Target::Compartment(i), t);
            let gl = 1.0 / c.tau_m_ms;
            let (g_up, v_up) = match c.parent {
                None => (c.coupling_per_ms * c.bap_gain, v.min(s.v_peak_mv)),
                Some(p) => (c.coupling_per_ms, vd[p]),
            };
            let mut g = gl + g_up;
            let mut b = gl * rest + g_up * v_up + isyn + iext;
            for &ch in &children[i] {
                let gc = spec.compartments[ch].coupling_per_ms;
                g += gc;
                b += gc * vd[ch];
            }
            let vinf = b / g;
            vd_new[i] = vinf + (vd[i] - vinf) * (-g * h).exp();
        }
        // 3. Soma.
        let vs = v.min(s.v_peak_mv);
        let mut isoma = ((soma_syn.ampa + soma_syn.nmda) * k.df_exc(vs, rest)
            - soma_syn.gaba * k.df_inh(vs, rest))
            * syn_gain
            + stim.current_at(Target::Soma, t)
            + s.tonic_current;
        let mut g_load = 0.0;
        for (i, c) in spec.compartments.iter().enumerate() {
            if c.parent.is_none() {
                isoma += c.forward_gain * c.coupling_per_ms * vd[i];
                g_load += c.forward_gain * c.coupling_per_ms;
            }
        }
        let offset = if at.enabled {
            theta.clamp(at.min, at.max)
        } else {
            0.0
        };
        let mut fired_at = None;
        let mut crossed = false;
        for j in 0..sub_n {
            let v_old = v;
            let i_eff = isoma - g_load * v - offset;
            let nv = v + hs * (0.04 * v * v + 5.0 * v + 140.0 - u + i_eff);
            let nu = u + hs * (s.a * (s.b * nv - u));
            v = nv.clamp(-150.0, s.v_peak_mv + 80.0);
            u = nu.clamp(-1000.0, 1000.0);
            if !v.is_finite() || !u.is_finite() {
                return Err(AmesError::invalid(format!(
                    "reference integration diverged at t = {t} ms (stimulus {})",
                    stim.id
                )));
            }
            if v >= s.v_peak_mv {
                crossed = true;
                let ts = t + f64::from(j) * hs;
                let tc = if cfg.interpolate_spikes {
                    let frac = ((s.v_peak_mv - v_old) / (v - v_old)).clamp(0.0, 1.0);
                    ts + frac * hs
                } else {
                    t + h
                };
                if tc >= refr_until {
                    fired_at = Some(tc);
                }
                break;
            }
        }
        if crossed {
            v = s.c;
            if let Some(tc) = fired_at {
                u += s.d;
                tr.spikes_ms.push(tc);
                refr_until = tc + s.refractory_ms;
                if at.enabled {
                    theta = (theta + at.increment).clamp(at.min, at.max);
                }
            }
        }
        // 4. Commit dendrites, events, decays.
        std::mem::swap(&mut vd, &mut vd_new);
        for (i, x) in vd.iter().enumerate() {
            let above = *x - rest >= cfg.dendritic_event_mv;
            if above && armed[i] {
                tr.comp_events.push((t + h, i as u32));
                armed[i] = false;
            } else if *x - rest < 0.5 * cfg.dendritic_event_mv {
                armed[i] = true;
            }
        }
        for st in syn.iter_mut().chain(std::iter::once(&mut soma_syn)) {
            st.ampa *= d_ampa;
            st.nmda *= d_nmda;
            st.gaba *= d_gaba;
        }
        theta *= d_theta;
    }
    while tr.soma_v.len() < n_rec {
        tr.soma_v.push(v.min(s.v_peak_mv) as f32);
        for (i, x) in vd.iter().enumerate() {
            tr.comp_v[i].push(*x as f32);
        }
    }
    Ok(tr)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::biological_reference::{CanonicalOptions, canonical};
    use crate::stimulus::{CurrentPulse, Protocol, Split};

    fn step_stim(amp: f64) -> Stimulus {
        Stimulus {
            id: "t".into(),
            split: Split::Train,
            protocol: Protocol::CurrentStep { amplitude: amp },
            duration_ms: 500.0,
            spikes: vec![],
            currents: vec![CurrentPulse {
                start_ms: 50.0,
                end_ms: 450.0,
                amplitude: amp,
                target: Target::Soma,
            }],
        }
    }

    #[test]
    fn active_dendrite_matches_engine_kernel_at_native_step() {
        use aarnn_rust::aarnn::dynamics::{
            ActiveDendriteSpec, DendriteStructureSignal, apply_active_dendritic_compartment,
        };
        let d = ActiveDendrite {
            enabled: true,
            ca_tau_ms: 120.0,
            plateau_tau_ms: 350.0,
            ca_influx_gain: 0.1,
            plateau_threshold: 1.0,
            plateau_gain: 0.4,
        };
        let spec = ActiveDendriteSpec {
            enabled: true,
            calcium_tau_ms: 120.0,
            plateau_tau_ms: 350.0,
            calcium_influx_gain: 0.1,
            plateau_threshold: 1.0,
            plateau_gain: 0.4,
        };
        let (mut ca1, mut pl1, mut ca2, mut pl2) = (0.0, 0.0, 0.0, 0.0);
        for step in 0..400 {
            let raw = if step % 7 == 0 { 25.0 } else { -3.0 };
            let (mut c1, mut c2) = (raw, raw);
            active_dendrite_step(&mut c1, &mut ca1, &mut pl1, 1.0, &d, 1.0);
            apply_active_dendritic_compartment(
                &mut c2,
                &mut ca2,
                &mut pl2,
                1.0,
                spec,
                DendriteStructureSignal {
                    local_stimulus: 0.0,
                    branching_gain: 1.0,
                },
            );
            assert!((c1 - c2).abs() < 1e-12, "step {step}: {c1} vs {c2}");
            assert!((ca1 - ca2).abs() < 1e-12);
            assert!((pl1 - pl2).abs() < 1e-12);
        }
        assert!(pl1 > 0.0, "the plateau engaged");
    }

    #[test]
    fn synaptic_filter_matches_engine_at_native_step() {
        use aarnn_rust::aarnn::dynamics::{NmdaGate, SynapticDriveParams, apply_synaptic_filter};
        use ndarray::Array1;
        let p = SynapticDriveParams {
            nmda_ratio: 0.25,
            synaptic_gain: 2.0,
            decay_ampa: (-1.0f64 / 5.0).exp(),
            decay_nmda: (-1.0f64 / 100.0).exp(),
            decay_gaba: (-1.0f64 / 10.0).exp(),
            neuromod_excitability_gain: 1.0,
        };
        let (mut a, mut n, mut g) = (Array1::zeros(1), Array1::zeros(1), Array1::zeros(1));
        let mut st = Syn::default();
        let vm = -55.0;
        for step in 0..200 {
            let raw = match step % 9 {
                0 => 1.5,
                4 => -0.7,
                _ => 0.0,
            };
            let out = apply_synaptic_filter(
                &Array1::from(vec![raw]),
                &mut a,
                &mut n,
                &mut g,
                Some(&Array1::from(vec![vm])),
                // This model reproduces the legacy input gate.
                NmdaGate::legacy(0.04),
                |_| p,
            )[0];
            // AMES order: deposit, read current, decay at step end.
            if raw > 0.0 {
                st.ampa += raw * 0.75;
                st.nmda += raw * 0.25 * nmda_gate(0.04, vm);
            } else {
                st.gaba += -raw;
            }
            let mine = (st.ampa + st.nmda - st.gaba) * 2.0;
            assert!((mine - out).abs() < 1e-9, "step {step}: {mine} vs {out}");
            st.ampa *= p.decay_ampa;
            st.nmda *= p.decay_nmda;
            st.gaba *= p.decay_gaba;
        }
    }

    #[test]
    fn rs_neuron_fires_and_adapts() {
        let r = canonical(&CanonicalOptions::default()).unwrap();
        let tr = simulate(&r.spec, &step_stim(14.0), &SimConfig::reference()).unwrap();
        assert!(tr.spikes_ms.len() >= 5, "spikes: {:?}", tr.spikes_ms);
        let isi: Vec<f64> = tr.spikes_ms.windows(2).map(|w| w[1] - w[0]).collect();
        assert!(isi.last().unwrap() > isi.first().unwrap(), "adaptation");
        let quiet = simulate(&r.spec, &step_stim(0.0), &SimConfig::reference()).unwrap();
        assert!(quiet.spikes_ms.is_empty());
        assert!((quiet.soma_v[100] as f64 - r.spec.rest_mv).abs() < 0.5);
    }

    #[test]
    fn production_step_is_close_but_not_identical() {
        let r = canonical(&CanonicalOptions::default()).unwrap();
        let a = simulate(&r.spec, &step_stim(14.0), &SimConfig::reference()).unwrap();
        let b = simulate(&r.spec, &step_stim(14.0), &SimConfig::aarnn_production()).unwrap();
        let (na, nb) = (a.spikes_ms.len() as i64, b.spikes_ms.len() as i64);
        assert!((na - nb).abs() <= na / 2 + 1, "{na} vs {nb}");
        assert_eq!(a.soma_v.len(), b.soma_v.len());
    }
}
