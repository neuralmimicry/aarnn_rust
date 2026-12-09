// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Circuit simulator (AMES module `circuit-simulator`).
//!
//! Interprets any [`Circuit`] on a stimulus in two modes:
//!
//! - [`SimMode::Ideal`]: continuous-time behaviour with exact parameters
//!   (what an ideal analogue fabric would do). Used to separate structural
//!   simplification error from device error.
//! - [`SimMode::SwitchedCapacitor`]: the AN231E04-class discrete-time
//!   behaviour. Each analogue block updates on its clock domain (period in
//!   biological time = 1 / (f_hw * time_scale)); coefficients are realised
//!   as 8-bit capacitor ratios and perturbed by capacitor mismatch; op-amps
//!   add input-referred offset and white noise (datasheet density over the
//!   clock bandwidth); outputs clip at the rails; comparators decide on clock
//!   edges with offset and the datasheet's half-to-one-and-a-half-period
//!   delay; multipliers quantise their second operand with the 8-bit SAR;
//!   look-up tables quantise input and output to 8 bits; digital blocks hold
//!   fixed-point state; DAC/ADC crossings between fabrics quantise; host or
//!   FPGA event scheduling quantises event times and amplitudes.
//!
//! Domains clocked faster than the simulation step are simulated as their
//! continuous-time equivalent with the realised (quantised) coefficients,
//! which is the standard oversampled-SC approximation. Everything is
//! deterministic from the mismatch seed.
//!
//! All hardware numbers produced here are SIMULATED.

use serde::{Deserialize, Serialize};

use crate::biological_reference::{NeuronSpec, Target};
use crate::circuit_ir::{Circuit, Domain, EventPath, NonlinearFn, NonlinearImpl, Primitive};
use crate::electrophysiology_model::{RECORD_DT_MS, Trace};
use crate::error::{AmesError, Result};
use crate::fpaa_resource_model::{DeviceModel, best_ratio};
use crate::stimulus::Stimulus;
use crate::util;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SimMode {
    Ideal,
    SwitchedCapacitor,
}

/// Which quantisation classes are simulated when quantisation is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct QuantisationClasses {
    /// Integrator capacitor ratios (8-bit) and their range clamps.
    pub ratios: bool,
    /// The SAR in multipliers (products such as the driving force).
    pub sar: bool,
    /// The SAR in the soma's squarer.
    pub sar_squarer: bool,
    /// The SAR in active-dendrite gain products (a subset of `sar`).
    pub sar_dendrite: bool,
    /// Lookup-table gates (input SAR and output codes).
    pub lut: bool,
    /// Event amplitudes.
    pub events: bool,
    /// DAC/ADC crossings between FPAA and FPGA.
    pub converters: bool,
    /// FPGA fixed point.
    pub fixed_point: bool,
}

impl Default for QuantisationClasses {
    fn default() -> Self {
        Self {
            ratios: true,
            sar: true,
            sar_squarer: true,
            sar_dendrite: true,
            lut: true,
            events: true,
            converters: true,
            fixed_point: true,
        }
    }
}

impl QuantisationClasses {
    /// Switches one class off by its CLI name; false if the name is unknown.
    pub fn disable(&mut self, name: &str) -> bool {
        let f = match name {
            "ratios" => &mut self.ratios,
            "sar" => {
                self.sar = false;
                &mut self.sar_squarer
            }
            "sar-products" => &mut self.sar,
            "sar-squarer" => &mut self.sar_squarer,
            "sar-dendrite" => &mut self.sar_dendrite,
            "lut" => &mut self.lut,
            "events" => &mut self.events,
            "converters" => &mut self.converters,
            "fixed-point" => &mut self.fixed_point,
            _ => return false,
        };
        *f = false;
        true
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CircuitSimConfig {
    pub mode: SimMode,
    pub device: Option<DeviceModel>,
    /// Device instance (mismatch and offsets) seed.
    pub mismatch_seed: u64,
    /// Offsets after auto-null (DS21: 250 uV typ) instead of intrinsic.
    pub autonull: bool,
    pub noise: bool,
    /// Capacitor mismatch between nominally equal ratios.
    pub mismatch: bool,
    /// Op-amp and comparator offsets.
    pub offsets: bool,
    /// Capacitor-ratio, SAR, LUT, converter, fixed-point and event
    /// quantisation (and clamping of unrealisable ratios).
    pub quantisation: bool,
    /// Per-class switches under `quantisation`, for attribution.
    #[serde(default)]
    pub quantisation_classes: QuantisationClasses,
    pub ideal_dt_ms: f64,
    pub min_dt_ms: f64,
    pub max_dt_ms: f64,
    /// External converter resolution between fabrics. ASSUMED 12 bit.
    pub dac_bits: u8,
    pub adc_bits: u8,
}

impl CircuitSimConfig {
    pub fn ideal() -> Self {
        Self {
            mode: SimMode::Ideal,
            device: None,
            mismatch_seed: 0,
            autonull: false,
            noise: false,
            mismatch: false,
            offsets: false,
            quantisation: false,
            quantisation_classes: QuantisationClasses::default(),
            ideal_dt_ms: 0.05,
            min_dt_ms: 0.01,
            max_dt_ms: 0.05,
            dac_bits: 12,
            adc_bits: 12,
        }
    }

    pub fn switched_capacitor(device: DeviceModel, mismatch_seed: u64) -> Self {
        Self {
            mode: SimMode::SwitchedCapacitor,
            device: Some(device),
            mismatch_seed,
            noise: true,
            mismatch: true,
            offsets: true,
            quantisation: true,
            ..Self::ideal()
        }
    }
}

#[derive(Debug, Clone)]
struct Prep {
    every: usize,
    /// Effective per-ms input gains (quantised, mismatched).
    gains: Vec<f64>,
    leak: f64,
    constant: f64,
    /// Offset contribution (per ms for integrators, units for others).
    offset: f64,
    noise_sigma: f64,
    euler: bool,
    analogue: bool,
    lo: f64,
    hi: f64,
    /// Fixed-point step for digital state (0 = none).
    q_step: f64,
    clock_period_ms: f64,
}

fn rails(c: &Circuit, i: usize, dev: Option<&DeviceModel>) -> (f64, f64) {
    let s = c.blocks[i].scale;
    let r = dev.map(|d| d.rail_v).unwrap_or(f64::INFINITY);
    (
        s.offset - r * s.units_per_volt,
        s.offset + r * s.units_per_volt,
    )
}

fn quantise(x: f64, lo: f64, hi: f64, bits: u8) -> f64 {
    if hi.is_nan() || lo.is_nan() || hi <= lo {
        return x;
    }
    let n = (1u64 << bits.min(30)) as f64 - 1.0;
    let q = ((x.clamp(lo, hi) - lo) / (hi - lo) * n).round();
    lo + q / n * (hi - lo)
}

/// Simulate one circuit on one stimulus. `spec` supplies synapse delays and
/// the compartment count for the trace layout.
pub fn simulate(
    circuit: &Circuit,
    spec: &NeuronSpec,
    stim: &Stimulus,
    cfg: &CircuitSimConfig,
) -> Result<Trace> {
    circuit.validate()?;
    stim.validate(spec)?;
    let sc = cfg.mode == SimMode::SwitchedCapacitor;
    let qc = cfg.quantisation_classes;
    let q = |class_on: bool| cfg.quantisation && class_on;
    let dev = if sc {
        Some(cfg.device.as_ref().ok_or_else(|| {
            AmesError::invalid("switched-capacitor simulation needs a device model")
        })?)
    } else {
        None
    };
    let nb = circuit.blocks.len();
    let ts = circuit.time_scale;
    let clock_ms = |b: usize| -> f64 {
        match circuit.blocks[b].domain {
            Domain::Analogue { clock } => circuit
                .clocks
                .get(usize::from(clock))
                .map(|c| 1000.0 / (c.f_hw_hz * ts))
                .unwrap_or(0.0),
            Domain::Digital { period_ms, .. } => period_ms,
        }
    };
    // Global step.
    let h = if sc {
        let mut m = cfg.max_dt_ms;
        for b in 0..nb {
            let p = clock_ms(b);
            if p > 0.0 {
                m = m.min(p);
            }
        }
        m.clamp(cfg.min_dt_ms, cfg.max_dt_ms)
    } else {
        cfg.ideal_dt_ms
    };
    let mut rng = fastrand::Rng::with_seed(util::mix(cfg.mismatch_seed, 0xC1C0));
    // Draws are taken even when an effect is disabled so that toggling one
    // non-ideality never changes the device instance of the others.
    let cap_sigma = dev.map(|d| d.cap_ratio_sigma).unwrap_or(0.0);
    let mm_draw = |r: &mut fastrand::Rng| {
        let x = util::normal(r) * cap_sigma;
        if cfg.mismatch { x } else { 0.0 }
    };
    // Self-feedback ratios and constant (reference) inputs draw from their
    // own stream, so the device instance of every other coefficient is the
    // same as before they were modelled.
    let mut rng_self = fastrand::Rng::with_seed(util::mix(cfg.mismatch_seed, 0x5E1F));
    let mut prep: Vec<Prep> = Vec::with_capacity(nb);
    for i in 0..nb {
        let b = &circuit.blocks[i];
        let analogue = b.domain.is_analogue();
        let period = clock_ms(i);
        let every = if sc && period > h {
            (period / h).round().max(1.0) as usize
        } else {
            1
        };
        let step_ms = h * every as f64;
        let (lo_r, hi_r) = rails(circuit, i, dev.filter(|_| analogue));
        let (mut lo, mut hi) = (lo_r, hi_r);
        if let Primitive::Integrator { lo: l, hi: u, .. } = b.prim {
            lo = lo.max(l);
            hi = hi.min(u);
        }
        let mut gains: Vec<f64> = b.inputs.iter().map(|t| t.gain).collect();
        let mut leak = match b.prim {
            Primitive::Integrator { leak_per_ms, .. } => leak_per_ms,
            _ => 0.0,
        };
        let mut offset = 0.0;
        let mut noise_sigma = 0.0;
        let mut q_step = 0.0;
        let mut constant = b.constant;
        if let (true, Some(d)) = (sc, dev) {
            if analogue {
                // A constant input is a reference voltage through a
                // capacitor ratio: it is mismatched like any other ratio
                // (its 8-bit level is not modelled: the reference is
                // programmable too).
                if b.constant != 0.0 && !b.prim.is_comparator() {
                    constant *= 1.0 + mm_draw(&mut rng_self);
                }
                let is_int = b.prim.is_integrator();
                // Realise coefficients as capacitor ratios at this clock.
                let tclk = if period > 0.0 { period } else { step_ms };
                let s_y = b.scale.units_per_volt;
                let mut cmax: f64 = 0.0;
                if is_int {
                    for (k, t) in b.inputs.iter().enumerate() {
                        if t.from == i {
                            // Self feedback is a capacitor ratio on the
                            // block's own output (scale ratio 1).
                            let c = t.gain.abs() * tclk;
                            let (cq, _) = if q(qc.ratios) {
                                best_ratio(c, d.cap_units_max)
                            } else {
                                (c, false)
                            };
                            let mm = 1.0 + mm_draw(&mut rng_self);
                            gains[k] = t.gain.signum() * cq * mm / tclk;
                            continue;
                        }
                        let s_ratio = circuit.blocks[t.from].scale.units_per_volt / s_y;
                        let c = (t.gain * s_ratio).abs() * tclk;
                        let (cq, _) = if q(qc.ratios) {
                            best_ratio(c, d.cap_units_max)
                        } else {
                            (c, false)
                        };
                        let mm = 1.0 + mm_draw(&mut rng);
                        gains[k] = t.gain.signum() * cq * mm / tclk / s_ratio;
                        cmax = cmax.max(cq);
                    }
                    if leak > 0.0 {
                        let (cq, _) = if q(qc.ratios) {
                            best_ratio(leak * tclk, d.cap_units_max)
                        } else {
                            (leak * tclk, false)
                        };
                        leak = cq * (1.0 + mm_draw(&mut rng)) / tclk;
                        cmax = cmax.max(cq);
                    }
                } else {
                    for g in gains.iter_mut() {
                        *g *= 1.0 + mm_draw(&mut rng);
                    }
                }
                if !b.prim.is_comparator() {
                    let autonull = cfg.autonull || circuit.autonull;
                    let sigma = if autonull {
                        250.0e-6
                    } else {
                        d.opamp_offset_sigma_v
                    };
                    let lim = if autonull {
                        1.0e-3
                    } else {
                        d.opamp_offset_max_v
                    };
                    let vos = util::truncated_normal(&mut rng, sigma, lim)
                        * if cfg.offsets { 1.0 } else { 0.0 };
                    let f_clk = if period > 0.0 {
                        1000.0 / (period * ts)
                    } else {
                        d.cab_clock_max_hz
                    };
                    let vn = if cfg.noise {
                        d.noise_v_per_rthz * (f_clk / 2.0).sqrt()
                    } else {
                        0.0
                    };
                    if is_int {
                        let c_ref = cmax.max(1e-6);
                        offset = vos * s_y * c_ref / tclk;
                        // Noise of all clock periods inside one update.
                        let n_clk = (step_ms / tclk).max(1.0);
                        noise_sigma = vn * s_y * c_ref * n_clk.sqrt();
                    } else {
                        offset = vos * s_y;
                        noise_sigma = vn * s_y;
                    }
                } else {
                    offset = util::truncated_normal(&mut rng, d.comparator_offset_sigma_v, 1.22e-3)
                        * b.scale.units_per_volt
                        * if cfg.offsets { 1.0 } else { 0.0 };
                }
            } else if let (true, Domain::Digital { bits, .. }) = (q(qc.fixed_point), b.domain) {
                let (l, u) = rails(circuit, i, Some(d));
                q_step = (u - l) / ((1u64 << bits.min(30)) as f64 - 1.0);
            }
        }
        // Calibration trims programmed into the circuit (a small extra
        // reference input on the block; its own mismatch is negligible).
        constant += circuit
            .calibration
            .iter()
            .filter(|c| c.block == i && c.name == crate::fpaa_calibration::TONIC_TRIM)
            .map(|c| c.value)
            .sum::<f64>();
        let self_term = b.inputs.iter().any(|t| t.from == i);
        let oversampled = period <= h;
        let euler = leak <= 0.0 || self_term || (sc && analogue && !oversampled);
        prep.push(Prep {
            every,
            gains,
            leak,
            constant,
            offset,
            noise_sigma,
            euler,
            analogue,
            lo,
            hi,
            q_step,
            clock_period_ms: if period > 0.0 { period } else { h },
        });
    }

    // Event schedule.
    let mut max_jump = vec![0.0f64; nb];
    for e in &circuit.events {
        max_jump[e.block] = max_jump[e.block].max(e.jump.abs());
    }
    let mut sched: Vec<(f64, usize)> = Vec::new();
    for &(t, s) in &stim.spikes {
        for (pi, e) in circuit.events.iter().enumerate() {
            if e.synapse != s as usize {
                continue;
            }
            let mut ta = t + e.delay_ms;
            if sc {
                let res_ms = match e.path {
                    EventPath::Host { resolution_hw_s } | EventPath::Fpga { resolution_hw_s } => {
                        resolution_hw_s / ts * 1000.0
                    }
                };
                if res_ms > 0.0 {
                    ta = (ta / res_ms).ceil() * res_ms;
                }
            }
            sched.push((ta, pi));
        }
    }
    sched.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));

    let steps = (stim.duration_ms / h).ceil() as usize;
    let rec_every = (RECORD_DT_MS / h).round().max(1.0) as usize;
    let n_rec = (stim.duration_ms / RECORD_DT_MS).floor() as usize;
    let mut out: Vec<f64> = circuit
        .blocks
        .iter()
        .map(|b| match b.prim {
            Primitive::Integrator { init, .. } => init,
            _ => 0.0,
        })
        .collect();
    let mut next = out.clone();
    let mut armed = vec![true; nb];
    let mut refr_until = vec![f64::NEG_INFINITY; nb];
    let mut crossed = vec![false; nb];
    let mut fired = vec![false; nb];
    let mut prev_cmp_x = vec![f64::NAN; nb];
    let mut noise_rng = fastrand::Rng::with_seed(util::mix(cfg.mismatch_seed, util::tag(&stim.id)));
    let n_comp = spec.compartments.len();
    let mut tr = Trace {
        record_dt_ms: RECORD_DT_MS,
        duration_ms: stim.duration_ms,
        soma_v: Vec::with_capacity(n_rec),
        comp_v: vec![Vec::with_capacity(n_rec); n_comp],
        ..Default::default()
    };
    let soma_peak = spec.soma.v_peak_mv;
    let (mut clipped, mut samples) = (0u64, 0u64);
    let mut next_ev = 0usize;
    let comb: Vec<usize> = (0..nb)
        .filter(|&i| {
            !circuit.blocks[i].prim.is_integrator() && !circuit.blocks[i].prim.is_comparator()
        })
        .collect();
    let ints: Vec<usize> = (0..nb)
        .filter(|&i| circuit.blocks[i].prim.is_integrator())
        .collect();
    let cmps: Vec<usize> = (0..nb)
        .filter(|&i| circuit.blocks[i].prim.is_comparator())
        .collect();
    let mut ext = vec![0.0f64; nb];

    // Value of `src` as seen by `dst` (converter between fabrics).
    let read = |out: &[f64], src: usize, dst: usize| -> f64 {
        let x = out[src];
        if !sc {
            return x;
        }
        let (sa, da) = (prep[src].analogue, prep[dst].analogue);
        if sa == da || !q(qc.converters) {
            return x;
        }
        let (l, u) = rails(circuit, src, dev);
        quantise(x, l, u, if sa { cfg.adc_bits } else { cfg.dac_bits })
    };

    for step in 0..steps {
        let t = step as f64 * h;
        if step % rec_every == 0 && tr.soma_v.len() < n_rec {
            tr.soma_v
                .push(out[circuit.probes.soma_v].min(soma_peak) as f32);
            for (k, p) in circuit.probes.compartments.iter().enumerate().take(n_comp) {
                tr.comp_v[k].push(p.map(|b| out[b] as f32).unwrap_or(f32::NAN));
            }
        }
        // Events in [t, t + h).
        while next_ev < sched.len() && sched[next_ev].0 < t + h {
            let e = &circuit.events[sched[next_ev].1];
            next_ev += 1;
            let mut jump = e.jump;
            if sc && q(qc.events) && max_jump[e.block] > 0.0 {
                let m = max_jump[e.block];
                jump = quantise(jump, -m, m, e.amplitude_bits);
            }
            if let Some(g) = e.gate {
                jump *= read(&out, g, e.block);
            }
            out[e.block] += jump;
        }
        // External currents.
        for x in ext.iter_mut() {
            *x = 0.0;
        }
        for c in &circuit.currents {
            ext[c.block] += c.gain * stim.current_at(c.target, t);
        }
        // Phase A: combinational blocks.
        for &i in &comb {
            if step % prep[i].every != 0 {
                continue;
            }
            let b = &circuit.blocks[i];
            let p = &prep[i];
            let y = match b.prim {
                Primitive::Sum => {
                    let mut x = p.constant;
                    for (k, tm) in b.inputs.iter().enumerate() {
                        x += p.gains[k] * read(&out, tm.from, i);
                    }
                    x
                }
                Primitive::Product => {
                    let a = p.gains[0] * read(&out, b.inputs[0].from, i);
                    let mut c = p.gains[1] * read(&out, b.inputs[1].from, i);
                    let dendrite =
                        matches!(b.role, crate::circuit_ir::BioRole::ActiveDendrite { .. });
                    if sc
                        && q(qc.sar)
                        && (!dendrite || qc.sar_dendrite)
                        && p.analogue
                        && let Some(d) = dev
                    {
                        let s = circuit.blocks[b.inputs[1].from].scale;
                        let v = (c - s.offset) / s.units_per_volt;
                        let vq = quantise(v, -d.sar_range_v, d.sar_range_v, d.sar_bits);
                        c = vq * s.units_per_volt + s.offset;
                    }
                    a * c
                }
                Primitive::Nonlinear { f, implementation } => {
                    let mut x = p.constant;
                    for (k, tm) in b.inputs.iter().enumerate() {
                        x += p.gains[k] * read(&out, tm.from, i);
                    }
                    match (sc && p.analogue, implementation, dev) {
                        (true, NonlinearImpl::Multiplier, Some(d))
                            if matches!(f, NonlinearFn::Square) && q(qc.sar_squarer) =>
                        {
                            let s = b
                                .inputs
                                .first()
                                .map(|tm| circuit.blocks[tm.from].scale)
                                .unwrap_or(b.scale);
                            let xv = (x - s.offset) / s.units_per_volt;
                            let q = quantise(xv, -d.sar_range_v, d.sar_range_v, d.sar_bits);
                            s.units_per_volt * s.units_per_volt * xv * q
                                + 2.0 * s.units_per_volt * s.offset * xv
                                + s.offset * s.offset
                        }
                        (true, NonlinearImpl::Lut, Some(d)) if q(qc.lut) => {
                            let s = b
                                .inputs
                                .first()
                                .map(|tm| circuit.blocks[tm.from].scale)
                                .unwrap_or(b.scale);
                            let span = d.sar_range_v * s.units_per_volt;
                            let xq = quantise(x, s.offset - span, s.offset + span, d.sar_bits);
                            let (l, u) = rails(circuit, i, dev);
                            quantise(f.eval(xq), l, u, d.lut_bits)
                        }
                        _ => f.eval(x),
                    }
                }
                _ => continue,
            };
            let mut y = y + p.offset;
            if p.noise_sigma > 0.0 {
                y += util::normal(&mut noise_rng) * p.noise_sigma;
            }
            if p.analogue && sc {
                samples += 1;
                if y < p.lo || y > p.hi {
                    clipped += 1;
                }
            }
            out[i] = y.clamp(p.lo, p.hi);
        }
        // Phase B: integrators (Jacobi).
        for &i in &ints {
            next[i] = out[i];
            if step % prep[i].every != 0 {
                continue;
            }
            let b = &circuit.blocks[i];
            let p = &prep[i];
            let dt = h * p.every as f64;
            let rest = match b.prim {
                Primitive::Integrator { rest, .. } => rest,
                _ => 0.0,
            };
            let mut x = p.constant + ext[i] + p.offset;
            for (k, tm) in b.inputs.iter().enumerate() {
                x += p.gains[k] * read(&out, tm.from, i);
            }
            let y0 = out[i];
            let mut y = if p.euler || p.leak <= 0.0 {
                y0 + dt * (x - p.leak * (y0 - rest))
            } else {
                let yinf = rest + x / p.leak;
                yinf + (y0 - yinf) * (-p.leak * dt).exp()
            };
            if p.noise_sigma > 0.0 {
                y += util::normal(&mut noise_rng) * p.noise_sigma;
            }
            if !y.is_finite() {
                return Err(AmesError::invalid(format!(
                    "circuit {} diverged in block {} at t = {t} ms",
                    circuit.name, b.id
                )));
            }
            if p.q_step > 0.0 {
                y = (y / p.q_step).round() * p.q_step;
            }
            if p.analogue && sc {
                samples += 1;
                if y < p.lo || y > p.hi {
                    clipped += 1;
                }
            }
            next[i] = y.clamp(p.lo, p.hi);
        }
        for &i in &ints {
            out[i] = next[i];
        }
        // Phase C: comparators and resets.
        let t_end = t + h;
        for &i in &cmps {
            crossed[i] = false;
            fired[i] = false;
            if step % prep[i].every != 0 {
                continue;
            }
            let b = &circuit.blocks[i];
            let p = &prep[i];
            let Primitive::Comparator {
                threshold,
                hysteresis,
                refractory_ms,
            } = b.prim
            else {
                continue;
            };
            let mut x = 0.0;
            for (k, tm) in b.inputs.iter().enumerate() {
                x += p.gains[k] * read(&out, tm.from, i);
            }
            let thr = threshold + p.offset;
            if armed[i] && x >= thr {
                crossed[i] = true;
                armed[i] = false;
                let x0 = prev_cmp_x[i];
                let interp = if x0.is_finite() && x > x0 {
                    t + h * ((thr - x0) / (x - x0)).clamp(0.0, 1.0)
                } else {
                    t_end
                };
                let tc = if sc {
                    // Clocked decision: datasheet delay 1/2..3/2 Td + 25 ns
                    // after the deciding clock edge. A comparator clocked
                    // slower than the step only knows the crossing at its
                    // tick.
                    let extra = dev.map(|d| d.comparator_delay_extra_s).unwrap_or(0.0);
                    let base = if p.clock_period_ms < h { interp } else { t_end };
                    base + (0.5 + noise_rng.f64()) * p.clock_period_ms + extra / ts * 1000.0
                } else {
                    interp
                };
                if tc >= refr_until[i] {
                    fired[i] = true;
                    refr_until[i] = tc + refractory_ms;
                    if i == circuit.probes.spike {
                        tr.spikes_ms.push(tc);
                    }
                }
            } else if x < thr - hysteresis.max(1e-9) {
                armed[i] = true;
            }
            prev_cmp_x[i] = x;
        }
        for &i in &ints {
            if let Primitive::Integrator {
                reset,
                reset2,
                lo,
                hi,
                ..
            } = circuit.blocks[i].prim
            {
                for r in [reset, reset2].into_iter().flatten() {
                    let hit = match r.on {
                        crate::circuit_ir::ResetOn::Crossing => crossed[r.trigger],
                        crate::circuit_ir::ResetOn::Fire => fired[r.trigger],
                    };
                    if hit {
                        out[i] = match r.mode {
                            crate::circuit_ir::ResetMode::SetTo(v) => v,
                            crate::circuit_ir::ResetMode::Add(d) => (out[i] + d).clamp(lo, hi),
                        };
                        if prep[i].q_step > 0.0 {
                            out[i] = (out[i] / prep[i].q_step).round() * prep[i].q_step;
                        }
                    }
                }
            }
        }
        // After a reset the comparator input jumps down; re-read it so the
        // interpolation baseline matches the reference.
        for &i in &cmps {
            if crossed[i] {
                let b = &circuit.blocks[i];
                let mut x = 0.0;
                for (k, tm) in b.inputs.iter().enumerate() {
                    x += prep[i].gains[k] * read(&out, tm.from, i);
                }
                prev_cmp_x[i] = x;
            }
        }
    }
    while tr.soma_v.len() < n_rec {
        tr.soma_v
            .push(out[circuit.probes.soma_v].min(soma_peak) as f32);
        for (k, p) in circuit.probes.compartments.iter().enumerate().take(n_comp) {
            tr.comp_v[k].push(p.map(|b| out[b] as f32).unwrap_or(f32::NAN));
        }
    }
    tr.saturation_fraction = if samples > 0 {
        clipped as f64 / samples as f64
    } else {
        0.0
    };
    // Compartment events are not derived for circuits (GNAT uses the
    // reference); arrivals are recorded for completeness.
    tr.arrivals = sched
        .iter()
        .map(|&(t, pi)| (t, circuit.events[pi].synapse as u32))
        .collect();
    let _ = Target::Soma;
    Ok(tr)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::biological_reference::{CanonicalOptions, canonical};
    use crate::circuit_generator::{GeneratorOptions, Genome, generate};
    use crate::electrophysiology_model::{SimConfig, simulate as ref_sim};
    use crate::fidelity_evaluator::{AcceptanceThresholds, EvalContext, evaluate};
    use crate::fpaa_resource_model::{An231e04, FpaaDevice};
    use crate::stimulus::{Split, SuiteSize, build_suite};

    #[test]
    fn ideal_full_circuit_reproduces_the_reference() {
        let r = canonical(&CanonicalOptions::default()).unwrap();
        let suite = build_suite(&r.spec, Split::Train, SuiteSize::Small, 3).unwrap();
        let c = generate(
            &r,
            &Genome::ideal(&r.spec),
            &GeneratorOptions::default(),
            None,
            "ideal",
        )
        .unwrap();
        let refs: Vec<_> = suite
            .stimuli
            .iter()
            .map(|s| ref_sim(&r.spec, s, &SimConfig::reference()).unwrap())
            .collect();
        let cand: Vec<_> = suite
            .stimuli
            .iter()
            .map(|s| simulate(&c, &r.spec, s, &CircuitSimConfig::ideal()).unwrap())
            .collect();
        for (s, (a, b)) in suite.stimuli.iter().zip(refs.iter().zip(&cand)) {
            eprintln!(
                "{}: ref {} spikes, ideal circuit {} spikes",
                s.id,
                a.spikes_ms.len(),
                b.spikes_ms.len()
            );
        }
        let rep = evaluate(
            &suite,
            &refs,
            &cand,
            &EvalContext::of(&r.spec),
            &AcceptanceThresholds::default(),
        )
        .unwrap();
        eprintln!("{:#?}", rep.metrics.per_stimulus);
        eprintln!(
            "bio {:.3} func {:.3} {:?}",
            rep.bio_mismatch, rep.functional_mismatch, rep.biological.failures
        );
        assert!(rep.biological.pass, "{:?}", rep.biological.failures);
    }

    #[test]
    fn quantisation_classes_partition_the_master_switch() {
        let r = canonical(&CanonicalOptions::default()).unwrap();
        let suite = build_suite(&r.spec, Split::Train, SuiteSize::Small, 3).unwrap();
        let dev = An231e04::default();
        let c = generate(
            &r,
            &Genome::all_analogue(&r.spec),
            &GeneratorOptions::default(),
            Some(dev.model()),
            "b",
        )
        .unwrap();
        let base = CircuitSimConfig::switched_capacitor(dev.model().clone(), 11);
        let mut off = base.clone();
        off.quantisation = false;
        let mut classes = base.clone();
        for name in [
            "ratios",
            "sar",
            "lut",
            "events",
            "converters",
            "fixed-point",
        ] {
            assert!(classes.quantisation_classes.disable(name), "{name}");
        }
        assert!(!classes.quantisation_classes.disable("bogus"));
        // The attribution subsets of `sar` are named too.
        let mut subsets = base.quantisation_classes;
        assert!(subsets.disable("sar-squarer") && subsets.disable("sar-dendrite"));
        let s = &suite.stimuli[0];
        let a = simulate(&c, &r.spec, s, &off).unwrap();
        let b = simulate(&c, &r.spec, s, &classes).unwrap();
        assert_eq!(a, b);
        let q = simulate(&c, &r.spec, s, &base).unwrap();
        assert_ne!(a, q);
    }

    #[test]
    fn switched_capacitor_variant_runs_and_is_deterministic() {
        let r = canonical(&CanonicalOptions::default()).unwrap();
        let suite = build_suite(&r.spec, Split::Train, SuiteSize::Small, 3).unwrap();
        let dev = An231e04::default();
        let c = generate(
            &r,
            &Genome::all_analogue(&r.spec),
            &GeneratorOptions::default(),
            Some(dev.model()),
            "b",
        )
        .unwrap();
        let cfg = CircuitSimConfig::switched_capacitor(dev.model().clone(), 11);
        let a = simulate(&c, &r.spec, &suite.stimuli[0], &cfg).unwrap();
        let b = simulate(&c, &r.spec, &suite.stimuli[0], &cfg).unwrap();
        assert_eq!(a, b);
        eprintln!(
            "SC: {} spikes, saturation {:.4}, clocks {:?}",
            a.spikes_ms.len(),
            a.saturation_fraction,
            c.clocks
        );
    }
}
